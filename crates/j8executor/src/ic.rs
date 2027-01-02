use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use j8framework::{Accessor, ElementKind, Env, FuncId, JsObject, JsSymbol, Mutation, Object, ShapeKey, ShapeRef, Slot, Trace, Tracer, Value, ValueKind};

type Kept = ShapeKey;

fn kept_from<'scope>(_: &Mutation<'scope>, h: ShapeRef<'scope>) -> Kept {
    ShapeKey::from(h)
}

const DEPTH: usize = 4;

fn addr(d: &Object<'_>) -> usize {
    d.props().shape_id().unwrap_or(0)
}

fn plain(d: &Object<'_>) -> bool {
    d.is_plain() && !d.props().is_dict()
}

#[derive(Clone, Copy)]
pub struct Before {
    shape: Option<ShapeKey>,
    len: usize,
    plain: bool,
}

impl From<JsObject<'_>> for Before {
    fn from(o: JsObject<'_>) -> Self {
        let d = o.get();
        Before { shape: d.props().shape().map(ShapeKey::from), len: d.props().len(), plain: plain(d) }
    }
}

/// What an [`Entry`] knows of the objects of its shape.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Found {
    #[default]
    Nothing,
    /// The property is in `slot` of the object.
    Own,
    /// The property is in `slot` of the prototype `depth` levels up. An object without properties has no shape, as one with a
    /// dictionary, which may have the property itself: this and [`Self::Absent`] hold for the former only.
    Inherited,
    /// Neither the object nor its `depth` prototypes, which are all it has, have the property.
    Absent,
    /// A store adds the property, which makes the object's shape `to`.
    Adds,
    /// The accessor in `slot` of the object, or of the prototype `depth` levels up, is to be called.
    Called,
}

/// What an access found for one shape. It holds only while the object and the prototypes looked at have the shapes they had.
#[derive(Default)]
struct Entry {
    shape: Cell<Option<ShapeKey>>,
    chain: [Cell<Option<ShapeKey>>; DEPTH],
    to: Cell<Option<ShapeKey>>,
    slot: Cell<u32>,
    depth: Cell<u8>,
    found: Cell<Found>,
    /// It is of typed arrays, and of nothing else: what those have of their own, but for their properties, are elements.
    typed: Cell<bool>,
    /// For an accessor, what is called.
    callee: Cell<CallSeen>,
}

fn id(c: &Cell<Option<ShapeKey>>) -> usize {
    c.get().map_or(0, ShapeKey::id)
}

impl Entry {
    fn levels(&self) -> &[Cell<Option<ShapeKey>>] {
        &self.chain[..usize::from(self.depth.get())]
    }

    fn holder<'scope>(&self, mut proto: Option<JsObject<'scope>>) -> Option<JsObject<'scope>> {
        let mut last = None;
        for c in self.levels() {
            let p = proto?;
            let d = p.get();
            if addr(d) != id(c) || !plain(d) {
                return None;
            }
            proto = d.proto();
            last = Some(p);
        }
        last
    }

    fn chain_intact(&self, mut proto: Option<JsObject<'_>>) -> bool {
        for c in self.levels() {
            let Some(p) = proto else { return false };
            let d = p.get();
            if addr(d) != id(c) || !plain(d) {
                return false;
            }
            proto = d.proto();
        }
        proto.is_none()
    }

    #[expect(clippy::inline_always, reason = "the property-load handler keeps its cache hit inline")]
    #[inline(always)]
    fn get<'scope>(&self, d: &Object<'scope>) -> Option<Value<'scope>> {
        if addr(d) != id(&self.shape) || !self.is_of(d) {
            return None;
        }
        match self.found.get() {
            Found::Own => d.props().read_data(self.slot.get() as usize),
            Found::Inherited if !d.props().is_dict() => self.holder(d.proto())?.props().read_data(self.slot.get() as usize),
            Found::Absent => (!d.props().is_dict() && self.chain_intact(d.proto())).then_some(Value::Undefined),
            Found::Nothing | Found::Inherited | Found::Adds | Found::Called => None,
        }
    }

    /// Whether the object is of the sort this is of.
    #[expect(clippy::inline_always, reason = "part of the cache hit that the property-load handler keeps inline")]
    #[inline(always)]
    fn is_of(&self, d: &Object<'_>) -> bool {
        d.is_plain() && !self.typed.get() || self.typed.get() && d.element_kind().is_some()
    }

    /// The accessor to call for the object.
    #[inline]
    fn accessor<'scope>(&self, d: &Object<'scope>) -> Option<Accessor<'scope>> {
        if self.found.get() != Found::Called || addr(d) != id(&self.shape) || !self.is_of(d) || d.props().is_dict() {
            return None;
        }
        let slot = self.slot.get() as usize;
        if self.depth.get() == 0 { d.props().read_accessor(slot) } else { self.holder(d.proto())?.props().read_accessor(slot) }
    }

    #[inline]
    fn set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, v: Value<'scope>, assign: bool) -> bool {
        let d = o.get();
        if addr(d) != id(&self.shape) || !d.is_plain() {
            return false;
        }
        match self.found.get() {
            Found::Own => d.props().write_data(mc, self.slot.get() as usize, v),
            Found::Adds => {
                if d.props().is_dict() || d.non_extensible() || (assign && !self.chain_intact(d.proto())) {
                    return false;
                }
                let Some(to) = self.to.get() else { return false };
                o.push_to(mc, unsafe { to.handle() }, Slot::Data(v));
                true
            }
            Found::Nothing | Found::Inherited | Found::Absent | Found::Called => false,
        }
    }

    fn know(&self, shape: Option<ShapeKey>, found: Found, slot: usize, depth: usize, typed: bool, callee: CallSeen) {
        if let (Ok(slot), Ok(depth)) = (u32::try_from(slot), u8::try_from(depth)) {
            self.shape.set(shape);
            self.slot.set(slot);
            self.depth.set(depth);
            self.found.set(found);
            self.typed.set(typed);
            self.callee.set(callee);
        }
    }

    fn feedback(&self) -> Option<PropertyFeedback> {
        let to = match self.found.get() {
            Found::Own | Found::Inherited | Found::Called => None,
            Found::Adds => Some(self.to.get()?),
            Found::Nothing | Found::Absent => return None,
        };
        let chain = self.levels().iter().map(Cell::get).collect::<Option<Vec<_>>>()?;
        let slot = to.map_or(self.slot.get() as usize, |t| unsafe { t.shape() }.len() - 1);
        let called = (self.found.get() == Found::Called).then(|| self.callee.get());
        Some(PropertyFeedback { shape: self.shape.get(), slot, depth: chain.len(), chain, to, typed: self.typed.get(), called })
    }

    /// Where the objects of its shape have the property, as long as that is a value.
    fn way(&self) -> Option<PropertyWay> {
        let slot = match self.found.get() {
            Found::Own | Found::Inherited => Some(self.slot.get() as usize),
            Found::Absent => None,
            Found::Nothing | Found::Adds | Found::Called => return None,
        };
        let chain = self.levels().iter().map(Cell::get).collect::<Option<Vec<_>>>()?;
        Some(PropertyWay { shape: self.shape.get(), typed: self.typed.get(), chain, slot })
    }

    fn trace_keys(&self, t: &mut Tracer<'_>) {
        [&self.shape, &self.to].into_iter().chain(&self.chain).filter_map(Cell::get).for_each(|k| k.trace(t));
    }
}

/// The shapes an access remembers after its first.
const MORE: usize = 3;

/// The inline cache of one property access: what it found for the first few shapes it met. More than those are looked up each time.
#[derive(Default)]
pub struct Ic {
    first: Entry,
    more: OnceCell<Box<[Entry; MORE]>>,
    /// The entry filled last, which is what a tier compiles for.
    last: Cell<u8>,
    seen: Cell<u8>,
    /// How many private names it was of: a class has others each time it is made.
    names: Cell<u8>,
    /// The access was made.
    ran: Cell<bool>,
    /// The number of the private name it is of, or 0.
    private: Cell<u64>,
}

impl Ic {
    /// The most private names it learns of. What looks for one after those is not remembered.
    const MAX_NAMES: u8 = 8;
    /// What the access was made on, in `seen`: an object, the length of an array or of a string, another property of a string.
    const OBJECT: u8 = 1;
    const ARRAY_LENGTH: u8 = 1 << 3;
    const STRING_LENGTH: u8 = 1 << 1;
    const STRING_PROTO: u8 = 1 << 2;
    /// An accessor was found.
    const CALLED: u8 = 1 << 4;

    fn note(&self, receiver: u8) {
        self.seen.set(self.seen.get() | receiver);
    }

    /// Takes note that the access is made, by one that did not find here what it is of.
    pub fn note_run(&self) {
        self.ran.set(true);
    }

    pub fn has_run(&self) -> bool {
        self.ran.get()
    }

    #[inline]
    pub fn note_length(&self) {
        self.note_run();
        self.note(Self::STRING_LENGTH);
    }

    pub fn fill_primitive<'scope>(&self, mc: &Mutation<'scope>, proto: JsObject<'scope>, name: &str) {
        self.note(Self::STRING_PROTO);
        self.fill(mc, proto, name);
    }

    pub fn string_value<'scope>(&self, proto: JsObject<'scope>) -> Option<Value<'scope>> {
        (self.seen.get() & Self::STRING_PROTO != 0).then(|| self.probe(proto)).flatten()
    }

    #[inline(never)]
    fn probe<'scope>(&self, o: JsObject<'scope>) -> Option<Value<'scope>> {
        self.get(o)
    }

    fn entry(&self, i: u8) -> Option<&Entry> {
        match usize::from(i).checked_sub(1) {
            None => Some(&self.first),
            Some(i) => self.more.get()?.get(i),
        }
    }

    fn entries(&self) -> impl Iterator<Item = &Entry> {
        core::iter::once(&self.first).chain(self.more.get().into_iter().flat_map(|m| m.iter()))
    }

    /// The entry to fill for `shape`: the one it had, whose facts no longer hold, or a free one.
    fn room(&self, shape: Option<ShapeKey>) -> Option<&Entry> {
        let at = |used: bool| self.entries().position(|e| if used { e.found.get() != Found::Nothing && e.shape.get() == shape } else { e.found.get() == Found::Nothing });
        let i = match at(true).or_else(|| at(false)) {
            Some(i) => i,
            None if self.more.get().is_none() => {
                self.more.get_or_init(Box::default);
                1
            }
            None => return None,
        };
        let i = u8::try_from(i).ok()?;
        self.last.set(i);
        self.entry(i)
    }

    #[expect(clippy::inline_always, reason = "the property-load handler keeps its cache hit inline; with the string caller added the compiler stopped inlining it")]
    #[inline(always)]
    pub fn get<'scope>(&self, o: JsObject<'scope>) -> Option<Value<'scope>> {
        let d = o.get();
        self.first.get(d).or_else(|| self.get_more(d))
    }

    #[inline(never)]
    fn get_more<'scope>(&self, d: &Object<'scope>) -> Option<Value<'scope>> {
        if self.seen.get() & Self::ARRAY_LENGTH != 0
            && let Some(n) = d.array_length()
        {
            return Some(f64::from(n).into());
        }
        self.more.get()?.iter().find_map(|e| e.get(d))
    }

    /// The getter to call for the property.
    #[inline]
    pub fn getter<'scope>(&self, o: JsObject<'scope>) -> Option<JsObject<'scope>> {
        self.accessor(o)?.get
    }

    /// The setter to call for the property.
    #[inline]
    pub fn setter<'scope>(&self, o: JsObject<'scope>) -> Option<JsObject<'scope>> {
        self.accessor(o)?.set
    }

    #[inline]
    fn accessor<'scope>(&self, o: JsObject<'scope>) -> Option<Accessor<'scope>> {
        if self.seen.get() & Self::CALLED == 0 {
            return None;
        }
        let d = o.get();
        self.entries().find_map(|e| e.accessor(d))
    }

    #[inline]
    pub fn set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, v: Value<'scope>, assign: bool) -> bool {
        self.first.set(mc, o, v, assign) || self.more.get().is_some_and(|m| m.iter().any(|e| e.set(mc, o, v, assign)))
    }

    /// `length` is a property like any other only where an object has it: arrays and strings make it up, and those may have the
    /// shape of an object that has none. So it is remembered where it was found in the object itself, and nowhere else.
    fn name_ok(name: &str) -> bool {
        name != "NaN" && name != "Infinity" && !name.starts_with(|c: char| c.is_ascii_digit() || c == '-')
    }

    pub fn fill_get<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str) {
        if name == "length" && o.get().is_array() {
            return self.note(Self::ARRAY_LENGTH);
        }
        self.note(Self::OBJECT);
        self.fill(mc, o, name);
    }

    fn fill<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str) {
        self.find(mc, o, name, |slot, data| match slot {
            Slot::Data(_) => Some((data, CallSeen::None)),
            Slot::Accessor { get, .. } => Some((Found::Called, get?.into())),
        });
    }

    /// Remembers where the property is when `found` says what to do with what is in its slot; it gets what is found if that is a value.
    fn find<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str, found: impl Fn(Slot<'scope>, Found) -> Option<(Found, CallSeen)>) {
        let d = o.get();
        let typed = d.element_kind().is_some();
        d.settle(mc);
        if !Self::name_ok(name) || !(typed || d.is_plain()) || d.props().is_dict() {
            return;
        }
        let shape = d.props().shape().map(ShapeKey::from);
        if let Some(i) = d.props().position(name) {
            if let Some((found, callee)) = found(d.props().slot(i), Found::Own)
                && let Some(e) = self.room(shape)
            {
                self.know_call(found);
                e.know(shape, found, i, 0, typed, callee);
            }
            return;
        }
        if name == "length" && !typed {
            return;
        }
        let chain = [const { Cell::new(None) }; DEPTH];
        let mut proto = d.proto();
        let (mut slot, mut depth) = (0, 0);
        let mut what = found(Slot::Data(Value::Undefined), Found::Absent);
        while let Some(p) = proto {
            let Some(c) = chain.get(depth) else { return };
            let d = p.get();
            d.settle(mc);
            if !plain(d) {
                return;
            }
            c.set(d.props().shape().map(ShapeKey::from));
            depth += 1;
            if let Some(i) = d.props().position(name) {
                (what, slot) = (found(d.props().slot(i), Found::Inherited), i);
                break;
            }
            proto = d.proto();
        }
        if let Some((found, callee)) = what
            && let Some(e) = self.room(shape)
        {
            self.know_call(found);
            e.chain.iter().zip(&chain).for_each(|(to, from)| to.set(from.get()));
            e.know(shape, found, slot, depth, typed, callee);
        }
    }

    fn know_call(&self, found: Found) {
        if found == Found::Called {
            self.note(Self::CALLED);
        }
    }

    pub fn fill_set<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, name: &str, before: Before, assign: bool) {
        self.note(Self::OBJECT);
        let d = o.get();
        if !Self::name_ok(name) || !before.plain {
            return d.settle(mc);
        }
        let at = d.props().position(name).filter(|&i| matches!(d.props().slot(i), Slot::Data(_)));
        let Some(i) = at else {
            return self.find(mc, o, name, |slot, _| match slot {
                Slot::Accessor { set, .. } => Some((Found::Called, set?.into())),
                Slot::Data(_) => None,
            });
        };
        if !plain(d) {
            return;
        }
        let now = d.props().shape().map(ShapeKey::from);
        if now == before.shape {
            if d.props().attrs(i).writable()
                && let Some(e) = self.room(now)
            {
                e.know(now, Found::Own, i, 0, false, CallSeen::None);
            }
            return;
        }
        if name == "length" || d.props().len() != before.len + 1 || i != before.len || now.is_none() {
            return;
        }
        let chain = [const { Cell::new(None) }; DEPTH];
        let mut depth = 0;
        let mut proto = if assign { d.proto() } else { None };
        while let Some(p) = proto {
            let Some(c) = chain.get(depth) else { return };
            let pd = p.get();
            pd.settle(mc);
            if !plain(pd) || pd.props().position(name).is_some() {
                return;
            }
            c.set(pd.props().shape().map(ShapeKey::from));
            depth += 1;
            proto = pd.proto();
        }
        if let Some(e) = self.room(before.shape) {
            e.chain.iter().zip(&chain).for_each(|(to, from)| to.set(from.get()));
            e.to.set(now);
            e.know(before.shape, Found::Adds, 0, depth, false, CallSeen::None);
        }
    }

    #[inline]
    fn is_of(&self, key: JsSymbol<'_>) -> bool {
        key.get().private_key().is_some_and(|k| k.id() == self.private.get())
    }

    /// The value the object has under the private name `key`.
    #[inline]
    pub fn get_private<'scope>(&self, o: JsObject<'scope>, key: JsSymbol<'scope>) -> Option<Value<'scope>> {
        if self.is_of(key) { self.get(o) } else { None }
    }

    /// Stores what the object has under the private name `key`, or for an instruction that defines it, gives it that.
    #[inline]
    pub fn set_private<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, key: JsSymbol<'scope>, v: Value<'scope>) -> bool {
        self.is_of(key) && self.set(mc, o, v, false)
    }

    /// Remembers where the object has what the private name `key` stands for. An instruction that defined it tells what the
    /// object was `before`.
    pub fn fill_private<'scope>(&self, mc: &Mutation<'scope>, o: JsObject<'scope>, key: JsSymbol<'scope>, before: Option<Before>) {
        let d = o.get();
        d.settle(mc);
        let Some(key) = key.get().private_key().filter(|_| plain(d)) else { return };
        let Some(i) = d.props().position(key.text()).filter(|&i| d.props().attrs(i).writable()) else { return };
        if self.private.get() != key.id() {
            if self.names.get() == Self::MAX_NAMES {
                return;
            }
            self.names.set(self.names.get() + 1);
            self.entries().for_each(|e| e.found.set(Found::Nothing));
            self.private.set(key.id());
        }
        self.note(Self::OBJECT);
        let now = d.props().shape().map(ShapeKey::from);
        match before {
            None => {
                if let Some(e) = self.room(now) {
                    e.know(now, Found::Own, i, 0, false, CallSeen::None);
                }
            }
            Some(before) if before.plain && i == before.len && d.props().len() == i + 1 => {
                if let Some(e) = self.room(before.shape) {
                    e.to.set(now);
                    e.know(before.shape, Found::Adds, 0, 0, false, CallSeen::None);
                }
            }
            Some(_) => {}
        }
    }

    /// The number of the private name it is of.
    pub fn private(&self) -> Option<u64> {
        Some(self.private.get()).filter(|&id| id != 0)
    }

    pub fn feedback(&self) -> Option<PropertyFeedback> {
        (self.seen.get() & !Self::CALLED == Self::OBJECT).then(|| self.recorded()).flatten()
    }

    /// Where the load found the property in what it met.
    pub fn ways(&self) -> PropertyWays {
        let seen = self.seen.get();
        let found = || self.entries().filter(|e| e.found.get() != Found::Nothing);
        let ways: Vec<_> = found().filter_map(Entry::way).collect();
        let all = seen == Self::OBJECT && ways.len() == found().count();
        PropertyWays { ways, arrays: seen & Self::ARRAY_LENGTH != 0, strings: seen & Self::STRING_LENGTH != 0, all }
    }

    /// Whether it was of the length of arrays only.
    pub fn is_array_length(&self) -> bool {
        self.seen.get() == Self::ARRAY_LENGTH
    }

    pub fn string_feedback(&self) -> Option<StringFeedback> {
        match self.seen.get() {
            Self::STRING_LENGTH => Some(StringFeedback::Length),
            Self::STRING_PROTO => self.recorded().map(StringFeedback::Proto),
            _ => None,
        }
    }

    fn recorded(&self) -> Option<PropertyFeedback> {
        self.entry(self.last.get())?.feedback()
    }

    pub fn trace_keys(&self, t: &mut Tracer<'_>) {
        self.entries().for_each(|e| e.trace_keys(t));
    }
}

const EMPTY: usize = 1;

const DICT: usize = 2;

fn fast(d: &Object<'_>) -> usize {
    if d.props().is_dict() { DICT } else { d.props().shape_id().unwrap_or(EMPTY) }
}

#[derive(Default)]
pub struct GlobalIc {
    scope: Cell<usize>,
    global: Cell<usize>,
    slot: Cell<u32>,
    writable: Cell<bool>,
    /// For a script's binding, whose environment is in the property: its slot there. It stays there, and initialized.
    binding: Cell<Option<u32>>,
    /// For an accessor, its getter.
    getter: Cell<CallSeen>,
    /// The access was made.
    ran: Cell<bool>,
    keep: RefCell<Vec<Kept>>,
}

impl GlobalIc {
    /// Takes note that the access is made, by one that did not find here where the global is.
    pub fn note_run(&self) {
        self.ran.set(true);
    }

    pub fn has_run(&self) -> bool {
        self.ran.get()
    }

    #[inline]
    pub fn locate<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<(JsObject<'scope>, usize)> {
        let want = self.scope.get();
        if want == 0 || fast(scope.get()) != want {
            return None;
        }
        let holder = match self.global.get() {
            0 => scope,
            g if fast(global.get()) == g => global,
            _ => return None,
        };
        Some((holder, self.slot.get() as usize))
    }

    #[inline]
    pub fn get<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<Value<'scope>> {
        let (o, at) = self.locate(scope, global)?;
        match o.get().props().slot(at) {
            Slot::Data(v) if v.as_lazy().is_none() => match self.binding.get() {
                None => Some(v),
                Some(i) => Some(v.as_context()?.load(i as usize)),
            },
            _ => None,
        }
    }

    /// The getter that gives it, which the global object has.
    #[inline]
    pub fn getter<'scope>(&self, scope: JsObject<'scope>, global: JsObject<'scope>) -> Option<JsObject<'scope>> {
        if self.getter.get() == CallSeen::None {
            return None;
        }
        let (o, at) = self.locate(scope, global)?;
        o.get().props().read_accessor(at)?.get
    }

    /// Stores `v`, if it is known where to.
    #[inline]
    pub fn set<'scope>(&self, mc: &Mutation<'scope>, scope: JsObject<'scope>, global: JsObject<'scope>, v: Value<'scope>) -> bool {
        let Some((o, at)) = self.locate(scope, global).filter(|_| self.writable.get()) else { return false };
        let Slot::Data(held) = o.get().props().slot(at) else { return false };
        match (self.binding.get(), held.as_context()) {
            (None, _) => o.get().set_at(mc, at, v),
            (Some(i), Some(env)) => Env::set(env, mc, i as usize, v),
            (Some(_), None) => return false,
        }
        true
    }

    /// Takes note of where `name` is; `binding`: its slot, when a script binds it, and whether it can be written.
    pub fn fill<'scope>(&self, mc: &Mutation<'scope>, scope: JsObject<'scope>, global: JsObject<'scope>, name: &str, binding: Option<(usize, bool)>) {
        self.scope.set(0);
        self.binding.set(None);
        self.getter.set(CallSeen::None);
        let mut keep = self.keep.borrow_mut();
        keep.clear();
        let (sd, gd) = (scope.get(), global.get());
        if sd.props().is_dict() {
            return;
        }
        let (holder, at) = match (binding, sd.position(name)) {
            (Some((i, _)), Some(at)) => {
                let Ok(i) = u32::try_from(i) else { return };
                self.binding.set(Some(i));
                (None, at)
            }
            (None, None) if !gd.props().is_dict() => {
                let Some(at) = gd.position(name) else { return };
                match gd.props().slot(at) {
                    Slot::Data(_) => {}
                    Slot::Accessor { get: Some(get), .. } => self.getter.set(get.into()),
                    Slot::Accessor { get: None, .. } => return,
                }
                (Some(gd), at)
            }
            _ => return,
        };
        let Ok(slot) = u32::try_from(at) else { return };
        keep.extend(sd.props().shape().map(|s| kept_from(mc, s)));
        self.global.set(holder.map_or(0, |g| {
            keep.extend(g.props().shape().map(|s| kept_from(mc, s)));
            fast(g)
        }));
        self.slot.set(slot);
        self.writable.set(binding.map_or_else(|| gd.props().attrs(at).writable(), |(_, writable)| writable));
        self.scope.set(fast(sd));
    }
}

#[derive(Clone)]
pub struct PropertyFeedback {
    pub shape: Option<ShapeKey>,
    pub slot: usize,
    pub depth: usize,
    pub chain: Vec<ShapeKey>,
    pub to: Option<ShapeKey>,
    /// It is of typed arrays.
    pub typed: bool,
    /// The property is an accessor, whose function this is.
    pub called: Option<CallSeen>,
}

/// Where the objects of one shape have a property.
#[derive(Clone)]
pub struct PropertyWay {
    pub shape: Option<ShapeKey>,
    /// They are typed arrays.
    pub typed: bool,
    /// The prototypes up to the one that has it, or all there are when none has.
    pub chain: Vec<ShapeKey>,
    pub slot: Option<usize>,
}

/// What a load of a property met.
#[derive(Clone)]
pub struct PropertyWays {
    pub ways: Vec<PropertyWay>,
    /// It was of the length of an array.
    pub arrays: bool,
    /// It was of the length of a string.
    pub strings: bool,
    /// There was nothing else, as far as it is known.
    pub all: bool,
}

#[derive(Clone)]
pub enum StringFeedback {
    Length,
    Proto(PropertyFeedback),
}

#[derive(Clone)]
pub struct GlobalFeedback {
    pub scope: Option<ShapeKey>,
    pub global: Option<ShapeKey>,
    pub slot: usize,
    pub writable: bool,
    /// For a script's binding, whose environment is in the property: its slot there.
    pub binding: Option<u32>,
    /// For an accessor, the getter that was seen.
    pub getter: Option<CallSeen>,
}

impl GlobalIc {
    fn kept(&self, addr: usize) -> Option<ShapeKey> {
        self.keep.borrow().iter().copied().find(|k| k.id() == addr)
    }

    pub fn feedback(&self) -> Option<GlobalFeedback> {
        let scope = match self.scope.get() {
            0 | DICT => return None,
            EMPTY => None,
            a => Some(self.kept(a)?),
        };
        let global = match self.global.get() {
            0 => None,
            EMPTY | DICT => return None,
            g => Some(self.kept(g)?),
        };
        Some(GlobalFeedback {
            scope,
            global,
            slot: self.slot.get() as usize,
            writable: self.writable.get(),
            binding: self.binding.get(),
            getter: Some(self.getter.get()).filter(|&seen| seen != CallSeen::None),
        })
    }
}

impl GlobalIc {
    pub fn trace_keys(&self, t: &mut Tracer<'_>) {
        self.keep.borrow().iter().for_each(|k| k.trace(t));
    }
}

/// The types an arithmetic or compare instruction has seen (Discussion #153, 6a): its operands and, for an
/// arithmetic one, its result.
#[derive(Default)]
pub struct TypeHistory {
    seen: Cell<u8>,
    /// Of a keyed access of typed arrays: the kind of their elements, by its place among [`ElementKind::ALL`] from 1 on, or `SEVERAL`.
    kind: Cell<u8>,
    /// How often in a row it recorded nothing new.
    same: Cell<u16>,
}

impl TypeHistory {
    /// A number that is an int32 (not `-0`).
    pub const INT32: u8 = 1;
    /// Any other number.
    pub const F64: u8 = 2;
    pub const STRING: u8 = 4;
    pub const BIGINT: u8 = 8;
    /// Anything else: undefined, null, booleans, symbols, objects.
    pub const OTHER: u8 = 16;
    /// An int32 operation whose result was not an int32.
    pub const OVERFLOW: u8 = 32;
    const SEVERAL: u8 = u8::MAX;
    /// After as many times nothing new is expected: about as many as it takes to be compiled.
    const SETTLED: u16 = 1000;

    pub fn of(v: Value<'_>) -> u8 {
        match v.kind() {
            ValueKind::Number(n) => {
                #[expect(clippy::cast_possible_truncation, reason = "checked to round-trip")]
                let int = n == f64::from(n as i32) && !(n == 0.0 && n.is_sign_negative());
                if int { Self::INT32 } else { Self::F64 }
            }
            ValueKind::String(_) => Self::STRING,
            ValueKind::BigInt(_) => Self::BIGINT,
            _ => Self::OTHER,
        }
    }

    /// Records an operation on `operands` (their types) that gave `result`.
    #[inline]
    pub fn record_result(&self, operands: u8, result: Value<'_>) {
        let result = Self::of(result);
        let overflow = operands == Self::INT32 && result == Self::F64;
        self.record(operands | result | if overflow { Self::OVERFLOW } else { 0 });
    }

    #[inline]
    pub fn record(&self, seen: u8) {
        let old = self.seen.get();
        if old | seen == old {
            self.same.set(self.same.get().saturating_add(1));
        } else {
            self.seen.set(old | seen);
            self.same.set(0);
        }
    }

    /// Records a keyed access of `target`.
    pub fn record_element(&self, target: Value<'_>, key: Value<'_>) {
        let seen = Elements::of(target, key);
        if seen == Elements::TYPED
            && let Some(kind) = target.as_object().and_then(|o| o.get().element_kind())
        {
            let now = kind as u8 + 1;
            match self.kind.get() {
                0 => self.kind.set(now),
                had if had != now => self.kind.set(Self::SEVERAL),
                _ => {}
            }
        }
        self.record(seen);
    }

    /// The kind of the typed arrays a keyed access was of, when all were of one.
    pub(crate) fn element_kind(&self) -> Option<ElementKind> {
        ElementKind::ALL.get(usize::from(self.kind.get()).checked_sub(1)?).copied()
    }

    pub fn seen(&self) -> u8 {
        self.seen.get()
    }

    /// Something else than it recorded is to be expected.
    pub(crate) fn unsettle(&self) {
        self.same.set(0);
    }

    /// Whether recording more is not worth the time.
    #[inline]
    pub(crate) fn settled(&self) -> bool {
        self.same.get() >= Self::SETTLED
    }
}

/// What a keyed access was of, in a `TypeHistory`.
pub struct Elements;

impl Elements {
    /// An element an array has.
    pub const PRESENT: u8 = 1;
    /// An array, but no element it has: one is appended, a name.
    pub const ARRAY: u8 = 2;
    pub const TYPED: u8 = 4;
    pub const STRING: u8 = 8;
    /// Anything else.
    pub const OTHER: u8 = 16;

    pub fn of(target: Value<'_>, key: Value<'_>) -> u8 {
        match target.kind() {
            ValueKind::Object(o) if o.is_array() => {
                #[expect(clippy::cast_precision_loss, reason = "lengths are below 2^32")]
                let present = key.as_number().is_some_and(|i| i >= 0.0 && i < o.elements().len() as f64);
                if present { Self::PRESENT } else { Self::ARRAY }
            }
            ValueKind::Object(o) if o.get().element_kind().is_some() => Self::TYPED,
            ValueKind::String(_) => Self::STRING,
            _ => Self::OTHER,
        }
    }
}

/// What a call has seen (6d): nothing yet, one target, or several.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallSeen {
    #[default]
    None,
    /// A closure of this function.
    Function(FuncId),
    /// A native function, by address.
    Native(usize),
    Many,
}

impl From<JsObject<'_>> for CallSeen {
    #[inline]
    fn from(o: JsObject<'_>) -> Self {
        match (o.closure(), o.native()) {
            (Some(c), _) => Self::Function(c.func),
            (None, Some(n)) => Self::Native(n.f as usize),
            _ => Self::Many,
        }
    }
}

/// The call feedback of one instruction.
#[derive(Default)]
pub struct CallIc(Cell<CallSeen>);

impl CallIc {
    #[inline]
    pub fn record(&self, callee: Value<'_>) {
        let now = callee.as_object().map_or(CallSeen::Many, CallSeen::from);
        let old = self.0.get();
        if old != now && old != CallSeen::Many {
            self.0.set(if old == CallSeen::None { now } else { CallSeen::Many });
        }
    }

    pub fn seen(&self) -> CallSeen {
        self.0.get()
    }
}
