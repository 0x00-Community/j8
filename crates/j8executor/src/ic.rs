use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};

use j8framework::{ElementKind, Env, FuncId, JsObject, Mutation, Object, ShapeKey, ShapeRef, Slot, Trace, Tracer, Value, ValueKind};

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
        if addr(d) != id(&self.shape) || !d.is_plain() {
            return None;
        }
        match self.found.get() {
            Found::Own => d.props().read_data(self.slot.get() as usize),
            Found::Inherited if !d.props().is_dict() => self.holder(d.proto())?.props().read_data(self.slot.get() as usize),
            Found::Absent => (!d.props().is_dict() && self.chain_intact(d.proto())).then_some(Value::Undefined),
            Found::Nothing | Found::Inherited | Found::Adds => None,
        }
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
            Found::Nothing | Found::Inherited | Found::Absent => false,
        }
    }

    fn know(&self, shape: Option<ShapeKey>, found: Found, slot: usize, depth: usize) {
        if let (Ok(slot), Ok(depth)) = (u32::try_from(slot), u8::try_from(depth)) {
            self.shape.set(shape);
            self.slot.set(slot);
            self.depth.set(depth);
            self.found.set(found);
        }
    }

    fn feedback(&self) -> Option<PropertyFeedback> {
        let to = match self.found.get() {
            Found::Own | Found::Inherited => None,
            Found::Adds => Some(self.to.get()?),
            Found::Nothing | Found::Absent => return None,
        };
        let chain = self.levels().iter().map(Cell::get).collect::<Option<Vec<_>>>()?;
        let slot = to.map_or(self.slot.get() as usize, |t| unsafe { t.shape() }.len() - 1);
        Some(PropertyFeedback { shape: self.shape.get(), slot, depth: chain.len(), chain, to })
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
}

impl Ic {
    /// What the access was made on, in `seen`: an object, the length of an array or of a string, another property of a string.
    const OBJECT: u8 = 1;
    const ARRAY_LENGTH: u8 = 1 << 3;
    const STRING_LENGTH: u8 = 1 << 1;
    const STRING_PROTO: u8 = 1 << 2;

    fn note(&self, receiver: u8) {
        self.seen.set(self.seen.get() | receiver);
    }

    #[inline]
    pub fn note_length(&self) {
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

    fn fill<'scope>(&self, _: &Mutation<'scope>, o: JsObject<'scope>, name: &str) {
        let d = o.get();
        if !Self::name_ok(name) || !plain(d) {
            return;
        }
        let shape = d.props().shape().map(ShapeKey::from);
        if let Some(i) = d.props().position(name) {
            if matches!(d.props().slot(i), Slot::Data(_))
                && let Some(e) = self.room(shape)
            {
                e.know(shape, Found::Own, i, 0);
            }
            return;
        }
        if name == "length" {
            return;
        }
        let chain = [const { Cell::new(None) }; DEPTH];
        let mut proto = d.proto();
        let mut found = Found::Absent;
        let (mut slot, mut depth) = (0, 0);
        while let Some(p) = proto {
            let Some(c) = chain.get(depth) else { return };
            let d = p.get();
            if !plain(d) {
                return;
            }
            c.set(d.props().shape().map(ShapeKey::from));
            depth += 1;
            if let Some(i) = d.props().position(name) {
                if !matches!(d.props().slot(i), Slot::Data(_)) {
                    return;
                }
                (found, slot) = (Found::Inherited, i);
                break;
            }
            proto = d.proto();
        }
        if let Some(e) = self.room(shape) {
            e.chain.iter().zip(&chain).for_each(|(to, from)| to.set(from.get()));
            e.know(shape, found, slot, depth);
        }
    }

    pub fn fill_set<'scope>(&self, _: &Mutation<'scope>, o: JsObject<'scope>, name: &str, before: Before, assign: bool) {
        self.note(Self::OBJECT);
        if !Self::name_ok(name) || !before.plain {
            return;
        }
        let d = o.get();
        let Some(i) = d.props().position(name) else { return };
        if !plain(d) || !matches!(d.props().slot(i), Slot::Data(_)) {
            return;
        }
        let now = d.props().shape().map(ShapeKey::from);
        if now == before.shape {
            if d.props().attrs(i).writable()
                && let Some(e) = self.room(now)
            {
                e.know(now, Found::Own, i, 0);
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
            e.know(before.shape, Found::Adds, 0, depth);
        }
    }

    pub fn feedback(&self) -> Option<PropertyFeedback> {
        (self.seen.get() == Self::OBJECT).then(|| self.recorded()).flatten()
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
    keep: RefCell<Vec<Kept>>,
}

impl GlobalIc {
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
            (None, None) if !gd.props().is_dict() => match gd.position(name).filter(|&i| matches!(gd.props().slot(i), Slot::Data(_))) {
                Some(at) => (Some(gd), at),
                None => return,
            },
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
        Some(GlobalFeedback { scope, global, slot: self.slot.get() as usize, writable: self.writable.get(), binding: self.binding.get() })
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

/// The call feedback of one instruction.
#[derive(Default)]
pub struct CallIc(Cell<CallSeen>);

impl CallIc {
    #[inline]
    pub fn record(&self, callee: Value<'_>) {
        let now = match callee.kind() {
            ValueKind::Object(o) => match (o.closure(), o.native()) {
                (Some(c), _) => CallSeen::Function(c.func),
                (None, Some(n)) => CallSeen::Native(n.f as usize),
                _ => CallSeen::Many,
            },
            _ => CallSeen::Many,
        };
        let old = self.0.get();
        if old != now && old != CallSeen::Many {
            self.0.set(if old == CallSeen::None { now } else { CallSeen::Many });
        }
    }

    pub fn seen(&self) -> CallSeen {
        self.0.get()
    }
}
