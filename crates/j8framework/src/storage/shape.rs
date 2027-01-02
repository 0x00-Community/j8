use alloc::vec::Vec;
use core::hash::BuildHasherDefault;
use core::num::NonZeroUsize;

use crate::{Handle, HandleSlot, Weak};
use j8lockfree::{AtomicRefCell, OnceBox};

use crate::Collect;
use rustc_hash::FxHasher;

use crate::Store;
use crate::{Erased, GcCell, GcSlot, IsoCell, Mutation, Object, Property, ScopeLocal, Slot, SmallStr, Value, ValueCell, erase};

const LINEAR: usize = 8;

const INDEX_AFTER: u32 = 4;

pub(crate) const MAX_FAST: usize = 64;

/// The most properties of a wide object (`Object::widen`) that a removed or redefined one leaves fast, and of one that leaves
/// its dictionary.
const MAX_WIDE: usize = 1024;

const INLINE: usize = 4;

/// The most properties an object has in itself and one leaf behind it.
pub(crate) const FLAT: usize = INLINE + Store::FAN;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attrs(u8);

impl Attrs {
    const ENUMERABLE: u8 = 1;
    const WRITABLE: u8 = 1 << 1;
    const CONFIGURABLE: u8 = 1 << 2;
    const ACCESSOR: u8 = 1 << 3;

    pub fn enumerable(self) -> bool {
        self.0 & Self::ENUMERABLE != 0
    }

    pub fn writable(self) -> bool {
        self.0 & Self::WRITABLE != 0
    }

    pub fn configurable(self) -> bool {
        self.0 & Self::CONFIGURABLE != 0
    }
}

impl From<&Property<'_>> for Attrs {
    /// A shape tells accessors from values, so that who knows the shape of an object knows what is in its slots. An accessor is never writable here.
    fn from(p: &Property<'_>) -> Self {
        let what = match p.slot {
            Slot::Data(_) => u8::from(p.writable) * Self::WRITABLE,
            Slot::Accessor { .. } => Self::ACCESSOR,
        };
        Self(what | (u8::from(p.enumerable) * Self::ENUMERABLE) | (u8::from(p.configurable) * Self::CONFIGURABLE))
    }
}

impl<'scope> From<(Slot<'scope>, Attrs)> for Property<'scope> {
    fn from((slot, a): (Slot<'scope>, Attrs)) -> Self {
        Self { slot, enumerable: a.enumerable(), writable: a.writable(), configurable: a.configurable() }
    }
}

pub type ShapeRef<'scope> = Handle<'scope, Shape<'scope>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ShapeKey(NonZeroUsize);

impl ShapeKey {
    #[inline]
    pub fn id(self) -> usize {
        self.0.get()
    }

    pub unsafe fn shape<'a>(self) -> &'a Shape<'a> {
        unsafe { Handle::<'a, Shape<'a>>::from_id(self.id()) }.get().get()
    }

    pub unsafe fn handle<'scope>(self) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.id()) }
    }
}

unsafe impl crate::Trace for ShapeKey {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        unsafe { self.handle() }.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.trace(t);
    }
}

impl From<ShapeRef<'_>> for ShapeKey {
    fn from(h: ShapeRef<'_>) -> Self {
        Self(NonZeroUsize::new(h.id()).expect("a shape has an address"))
    }
}

paragc::brand!(pub ShapeBrand = for<'heap, 'scope> Shape<'scope>);

type Transition<'scope> = (SmallStr, Attrs, Weak<'scope, ShapeBrand>);

pub struct ShapeSide<'scope> {
    transitions: AtomicRefCell<Vec<Transition<'scope>>>,
    index: OnceBox<hashbrown::HashMap<SmallStr, u32, BuildHasherDefault<FxHasher>>>,
}

unsafe impl crate::Trace for ShapeSide<'_> {
    const NO_EDGES: bool = true;

    fn trace(&self, _: &mut crate::Tracer<'_>) {}
}

#[repr(C)]
pub struct Shape<'scope> {
    this: IsoCell<usize>,
    side: GcSlot<'scope, ShapeSide<'scope>>,
    len: u32,
    bytes: u32,
    searches: IsoCell<u32>,
    digit_keys: u32,
}

const _: () = assert!(core::mem::size_of::<Shape<'static>>().is_multiple_of(8), "the key table starts right after the shape");

unsafe impl crate::Trace for Shape<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.side.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.side.relocate(t);
    }
}

const KEY_END: usize = core::mem::size_of::<u32>();

impl<'scope> Shape<'scope> {
    fn tail(&self) -> *const u8 {
        (&raw const *self).wrapping_add(1).cast()
    }

    fn ends(&self) -> &[u32] {
        #[expect(clippy::cast_ptr_alignment, reason = "the tail starts at an 8-byte boundary")]
        unsafe {
            core::slice::from_raw_parts(self.tail().cast::<u32>(), self.len as usize)
        }
    }

    fn attr_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.tail().add(KEY_END * self.len as usize), self.len as usize) }
    }

    fn text(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.tail().add((KEY_END + 1) * self.len as usize), self.bytes as usize) }
    }

    fn build<'k>(mc: &Mutation<'scope>, keys: impl Iterator<Item = (&'k str, Attrs)> + Clone) -> ShapeRef<'scope> {
        let n = |x: usize| u32::try_from(x).expect("a shape is smaller than 4 GiB");
        let (len, bytes) = keys.clone().fold((0, 0), |(l, b), (k, _)| (l + 1, b + k.len()));
        let digit_keys = keys.clone().any(|(k, _)| k.as_bytes().first().is_some_and(u8::is_ascii_digit));
        let s = Self { this: IsoCell::new(0), side: GcSlot::default(), len: n(len), bytes: n(bytes), searches: IsoCell::new(0), digit_keys: u32::from(digit_keys) };
        let fill = |t: &mut [core::mem::MaybeUninit<u8>]| {
            let (ends, rest) = t.split_at_mut(KEY_END * len);
            let (attrs, text) = rest.split_at_mut(len);
            let mut end = 0;
            for (i, (k, a)) in keys.enumerate() {
                text[end..end + k.len()].iter_mut().zip(k.as_bytes()).for_each(|(d, &b)| _ = d.write(b));
                end += k.len();
                ends[KEY_END * i..KEY_END * (i + 1)].iter_mut().zip(n(end).to_ne_bytes()).for_each(|(d, b)| _ = d.write(b));
                attrs[i].write(a.0);
            }
        };
        let tail = (KEY_END + 1) * len + bytes;
        let h = mc.gc_scope().alloc_handle_tail(s, tail, fill);
        h.this.set(h.id());
        if len > LINEAR {
            h.get().side_or_new(mc);
        }
        h
    }

    pub fn handle(&self, _: &Mutation<'scope>) -> ShapeRef<'scope> {
        unsafe { Handle::from_id(self.this.get()) }
    }

    pub fn id(&self) -> usize {
        self.this.get()
    }

    pub(crate) fn digit_keys(&self) -> bool {
        self.digit_keys != 0
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn keys(&self) -> impl Iterator<Item = (&str, Attrs)> + Clone + '_ {
        (0..self.len()).map(|i| (self.key(i), self.attrs(i)))
    }

    fn side(&self) -> Option<&ShapeSide<'scope>> {
        self.side.get().map(ScopeLocal::get)
    }

    fn side_or_new(&self, mc: &Mutation<'scope>) -> &ShapeSide<'scope> {
        if let Some(s) = self.side() {
            return s;
        }
        let s = mc.alloc(ShapeSide { transitions: AtomicRefCell::new(Vec::new()), index: OnceBox::default() });
        self.side.set(mc.gc_scope(), Some(s));
        ScopeLocal::get(s)
    }

    pub fn find(&self, key: &str) -> Option<usize> {
        if let Some(m) = self.side().and_then(|s| s.index.get()) {
            return m.get(key).map(|&i| i as usize);
        }
        if self.len() > LINEAR
            && let Some(side) = self.side()
            && {
                let n = self.searches.get();
                self.searches.set(n.saturating_add(1));
                n >= INDEX_AFTER
            }
        {
            let m = side.index.get_or_init(|| self.keys().zip(0u32..).map(|((k, _), i)| (SmallStr::from(k), i)).collect());
            return m.get(key).map(|&i| i as usize);
        }
        self.keys().position(|(k, _)| k == key)
    }

    pub fn key(&self, i: usize) -> &str {
        let ends = self.ends();
        let start = if i == 0 { 0 } else { ends[i - 1] as usize };
        unsafe { core::str::from_utf8_unchecked(&self.text()[start..ends[i] as usize]) }
    }

    pub fn attrs(&self, i: usize) -> Attrs {
        Attrs(self.attr_bytes()[i])
    }

    pub fn rooted(mc: &Mutation<'scope>, keys: &[(SmallStr, Attrs)]) -> ShapeRef<'scope> {
        Self::build(mc, keys.iter().map(|(k, a)| (&**k, *a)))
    }

    pub fn empty(mc: &Mutation<'scope>) -> ShapeRef<'scope> {
        Self::build(mc, core::iter::empty())
    }

    pub fn child(&self, mc: &Mutation<'scope>, key: &str, attrs: Attrs) -> ShapeRef<'scope> {
        let mut ts = self.side_or_new(mc).transitions.borrow_mut();
        if let Some(i) = ts.iter().position(|(k, a, _)| *a == attrs && **k == *key) {
            if let Some(child) = mc.upgrade(&ts[i].2) {
                return child.get().handle(mc);
            }
            ts.swap_remove(i);
        }
        // Only grow when every slot is live. Churn can then reuse the existing capacity.
        if ts.len() == ts.capacity() {
            ts.retain(|(_, _, weak)| !weak.is_cleared());
        }
        let child = Self::build(mc, self.keys().chain(core::iter::once((key, attrs))));
        ts.push((SmallStr::from(key), attrs, mc.weak::<ShapeBrand>(child.get())));
        child
    }
}

#[derive(Collect)]
struct Dict<'scope> {
    #[collect(require_static)]
    keys: Vec<(SmallStr, Attrs)>,
    #[collect(require_static)]
    index: Option<hashbrown::HashMap<SmallStr, u32, BuildHasherDefault<FxHasher>>>,
    slots: Vec<Slot<'scope>>,
}

impl Dict<'_> {
    fn reindex(&mut self) {
        self.index = (self.keys.len() > LINEAR).then(|| self.keys.iter().zip(0u32..).map(|((k, _), i)| (k.clone(), i)).collect());
    }

    fn find(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(m) => m.get(key).map(|&i| i as usize),
            None => self.keys.iter().position(|(k, _)| **k == *key),
        }
    }
}

#[repr(C)]
pub(crate) struct Cells<'scope> {
    inline: [ValueCell<'scope>; INLINE],
    /// The properties after those, or the dictionary with all of them
    store: GcSlot<'scope, Erased>,
    shape: HandleSlot<'scope, Shape<'scope>>,
}

/// The properties of an object that have strings for keys: in its cells as its shape says, or in a dictionary beside it.
#[derive(Clone, Copy)]
pub struct Props<'a, 'scope>(pub(crate) &'a Object<'scope>);

impl Default for Cells<'_> {
    fn default() -> Self {
        Self { shape: HandleSlot::default(), store: GcSlot::default(), inline: core::array::from_fn(|_| ValueCell::new(Value::Undefined)) }
    }
}

unsafe impl crate::Trace for Cells<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.shape.trace(t);
        self.store.trace(t);
        self.inline.iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.shape.relocate(t);
        self.store.relocate(t);
        self.inline.iter_mut().for_each(|c| c.relocate(t));
    }
}

impl<'scope> Cells<'scope> {
    pub(crate) const SHAPE_OFFSET: usize = core::mem::offset_of!(Cells<'static>, shape);
    pub(crate) const STORE_OFFSET: usize = core::mem::offset_of!(Cells<'static>, store);
    pub(crate) const INLINE_OFFSET: usize = core::mem::offset_of!(Cells<'static>, inline);
    pub(crate) const INLINE: usize = INLINE;

    /// Room for `n` properties, as far as one leaf has it: where one lies goes by how many there are.
    pub(crate) fn with_capacity(mc: &Mutation<'scope>, n: usize) -> Self {
        let store = (n > INLINE).then(|| Store::reserve(mc, n.min(FLAT) - INLINE).gc());
        Self { store: GcSlot::from(store), ..Self::default() }
    }
}

impl<'a, 'scope> Props<'a, 'scope> {
    fn dict_cell(self) -> Option<&'scope GcCell<'scope, Dict<'scope>>> {
        if !self.is_dict() {
            return None;
        }
        // SAFETY: that is what `with_dict` left there
        self.0.cells().store.get().map(|g| unsafe { g.cast::<GcCell<'scope, Dict<'scope>>>() }.get())
    }

    fn store(self) -> Option<Store<'scope>> {
        if self.is_dict() { None } else { self.0.cells().store.get().map(|g| unsafe { Store::from_gc(g) }) }
    }

    pub fn store_path(self, i: usize) -> Option<crate::StorePath> {
        self.store()?.path(i.checked_sub(INLINE)?)
    }

    #[inline]
    fn cell(self, i: usize) -> Option<&'a ValueCell<'scope>> {
        match i.checked_sub(INLINE) {
            None => Some(&self.0.cells().inline[i]),
            Some(k) => self.store()?.cell(k),
        }
    }

    #[inline]
    pub(crate) fn shape_ref(self) -> Option<&'scope Shape<'scope>> {
        self.0.cells().shape.get().map(|h| h.get().get())
    }

    #[inline]
    pub fn shape_id(self) -> Option<usize> {
        self.0.cells().shape.get().map(Handle::id)
    }

    #[inline]
    pub fn shape(self) -> Option<ShapeRef<'scope>> {
        self.0.cells().shape.get()
    }

    #[inline]
    pub fn is_dict(self) -> bool {
        self.0.in_dict()
    }

    pub fn len(self) -> usize {
        match self.dict_cell() {
            Some(d) => d.borrow().keys.len(),
            None => self.shape_ref().map_or(0, Shape::len),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn position(self, key: &str) -> Option<usize> {
        match self.dict_cell() {
            Some(d) => d.borrow().find(key),
            None => self.shape_ref()?.find(key),
        }
    }

    pub fn key(self, i: usize) -> SmallStr {
        match self.dict_cell() {
            Some(d) => d.borrow().keys[i].0.clone(),
            None => SmallStr::from(self.shape_ref().expect("a property's shape").key(i)),
        }
    }

    /// Whether keys may be array indices, which come before the others whenever properties are listed.
    pub fn may_have_indices(self) -> bool {
        self.shape_ref().is_none_or(Shape::digit_keys)
    }

    /// The positions of the properties in the order they are listed in: array indices from the lowest, then the others as they were added.
    pub fn listed(self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.len()).collect();
        if self.may_have_indices() {
            order.sort_by_cached_key(|&i| crate::index_of_str(&self.key(i)).map_or((true, 0), |n| (false, n)));
        }
        order
    }

    pub fn attrs(self, i: usize) -> Attrs {
        match self.dict_cell() {
            Some(d) => d.borrow().keys[i].1,
            None => self.shape_ref().expect("a property's shape").attrs(i),
        }
    }

    #[inline]
    pub fn read_data(self, i: usize) -> Option<Value<'scope>> {
        let v = self.cell(i)?.get();
        v.is_plain_slot().then_some(v)
    }

    #[inline]
    pub fn read_accessor(self, i: usize) -> Option<crate::Accessor<'scope>> {
        self.cell(i)?.get().as_accessor().map(|a| *a.get())
    }

    #[inline]
    pub fn write_data(self, mc: &Mutation<'scope>, i: usize, v: Value<'scope>) -> bool {
        let Some(c) = self.cell(i) else { return false };
        if c.get().as_accessor().is_some() {
            return false;
        }
        c.set(mc, v);
        true
    }

    #[inline]
    pub fn word(self, i: usize) -> Option<Value<'scope>> {
        if self.is_dict() {
            return None;
        }
        Some(self.cell(i).map_or(Value::Undefined, ValueCell::get))
    }

    #[inline]
    pub fn same_words(self, slots: &[(u16, Value<'scope>)]) -> bool {
        if self.is_dict() {
            return false;
        }
        let mut store = None;
        let mut loaded = false;
        for &(i, orig) in slots {
            let got = match usize::from(i).checked_sub(INLINE) {
                None => self.0.cells().inline[usize::from(i)].get(),
                Some(k) => {
                    if !loaded {
                        store = self.store();
                        loaded = true;
                    }
                    let Some(cell) = store.and_then(|s| s.cell(k)) else { return false };
                    cell.get()
                }
            };
            if got.bits() != orig.bits() {
                return false;
            }
        }
        true
    }

    #[inline]
    pub fn slot(self, i: usize) -> Slot<'scope> {
        match self.dict_cell() {
            Some(d) => d.borrow().slots[i],
            None => Slot::decode(self.cell(i).map_or(Value::Undefined, ValueCell::get)),
        }
    }

    pub fn get(self, i: usize) -> Property<'scope> {
        if let Some(d) = self.dict_cell() {
            let d = d.borrow();
            return Property::from((d.slots[i], d.keys[i].1));
        }
        Property::from((self.slot(i), self.attrs(i)))
    }

    pub fn lookup(self, key: &str) -> Option<(usize, Property<'scope>)> {
        match self.dict_cell() {
            Some(d) => {
                let d = d.borrow();
                d.find(key).map(|i| (i, Property::from((d.slots[i], d.keys[i].1))))
            }
            None => self.shape_ref()?.find(key).map(|i| (i, self.get(i))),
        }
    }

    #[inline]
    pub fn set_slot(self, mc: &Mutation<'scope>, i: usize, slot: Slot<'scope>) {
        match self.dict_cell() {
            Some(d) => d.borrow_mut(mc).slots[i] = slot,
            None => {
                if let Some(c) = self.cell(i) {
                    c.set(mc, slot.encode(mc));
                }
            }
        }
    }

    pub fn entries(self) -> Vec<(SmallStr, Property<'scope>)> {
        (0..self.len()).map(|i| (self.key(i), self.get(i))).collect()
    }

    fn to_dict(self) -> Dict<'scope> {
        let shape = self.shape_ref();
        let n = shape.map_or(0, Shape::len);
        let mut d = Dict {
            keys: (0..n).map(|i| (SmallStr::from(shape.expect("a fast shape").key(i)), shape.expect("a fast shape").attrs(i))).collect(),
            index: None,
            slots: (0..n).map(|i| Slot::decode(self.cell(i).map_or(Value::Undefined, ValueCell::get))).collect(),
        };
        d.reindex();
        d
    }

    fn with_dict(self, mc: &Mutation<'scope>, f: impl FnOnce(&mut Dict<'scope>)) {
        if !self.is_dict() {
            let d = mc.alloc(GcCell::new(mc, self.to_dict()));
            self.0.cells().store.set(mc.gc_scope(), Some(erase(d)));
            self.0.enter_dict();
            self.0.cells().shape.set(None);
            // Once in dictionary mode, only the dictionary should root property values.
            for cell in &self.0.cells().inline {
                cell.set(mc, Value::Undefined);
            }
        }
        f(&mut self.dict_cell().expect("just converted").borrow_mut(mc));
    }

    fn advance(self, mc: &Mutation<'scope>, from: Option<ShapeRef<'scope>>, to: ShapeRef<'scope>, slot: Slot<'scope>) -> bool {
        let n = to.len() - 1;
        let v = slot.encode(mc);
        match n.checked_sub(INLINE) {
            None => self.0.cells().inline[n].set(mc, v),
            Some(k) => {
                let cur = self.store();
                let grown = Store::put(cur, mc, k, k, v);
                if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                    self.0.cells().store.set(mc.gc_scope(), Some(grown.gc()));
                }
            }
        }
        if self.0.cells().shape.get() != from {
            return false;
        }
        self.0.cells().shape.set(Some(to));
        true
    }

    pub fn push(self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>, root: impl Fn() -> Option<ShapeRef<'scope>>) {
        let attrs = Attrs::from(&prop);
        while !self.is_dict() {
            let from = self.shape();
            let to = match from {
                Some(f) if !self.0.is_wide() && f.len() >= MAX_FAST => break,
                Some(f) => f.child(mc, key, attrs),
                None => match root() {
                    Some(r) => r.child(mc, key, attrs),
                    None => Shape::rooted(mc, &[(SmallStr::from(key), attrs)]),
                },
            };
            if self.advance(mc, from, to, prop.slot) {
                return;
            }
        }
        self.with_dict(mc, |d| {
            d.keys.push((SmallStr::from(key), attrs));
            d.slots.push(prop.slot);
            match &mut d.index {
                Some(m) => {
                    m.insert(SmallStr::from(key), u32::try_from(d.keys.len() - 1).expect("fewer than 2^32 properties"));
                }
                None => d.reindex(),
            }
        });
    }

    pub fn push_to(self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slot: Slot<'scope>) {
        loop {
            let from = self.shape();
            debug_assert_eq!(to.len(), from.map_or(0, |f| f.len()) + 1);
            if self.advance(mc, from, to, slot) {
                return;
            }
        }
    }

    /// Adds properties it does not have. A wide object gets one shape for all of them, not one for each.
    pub(crate) fn extend(self, mc: &Mutation<'scope>, new: &[(SmallStr, Property<'scope>)], root: impl Fn() -> Option<ShapeRef<'scope>>) {
        if new.len() < 2 || !self.0.is_wide() || self.is_dict() {
            return new.iter().for_each(|(k, p)| self.push(mc, k, *p, &root));
        }
        let added = new.iter().map(|(k, p)| (&**k, Attrs::from(p)));
        let to = match self.shape_ref() {
            Some(from) => Shape::build(mc, from.keys().chain(added)),
            None => Shape::build(mc, added),
        };
        self.fill_from(mc, self.len(), to, new.iter().map(|(_, p)| p.slot));
    }

    pub fn fill(self, mc: &Mutation<'scope>, to: ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        debug_assert!(self.shape_ref().is_none() && !self.is_dict());
        self.fill_from(mc, 0, to, slots);
    }

    /// Writes the properties from the `start`-th on, and then goes over to `to`.
    fn fill_from(self, mc: &Mutation<'scope>, start: usize, to: ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        for (i, slot) in (start..to.len()).zip(slots) {
            let v = slot.encode(mc);
            match i.checked_sub(INLINE) {
                None => self.0.cells().inline[i].set(mc, v),
                Some(k) => {
                    let cur = self.store();
                    let grown = Store::put(cur, mc, k, k, v);
                    if cur.is_none_or(|s| !ScopeLocal::ptr_eq(s.gc(), grown.gc())) {
                        self.0.cells().store.set(mc.gc_scope(), Some(grown.gc()));
                    }
                }
            }
        }
        self.0.cells().shape.set(Some(to));
    }

    /// Whether to give the object a shape of its own rather than a dictionary when a property is removed or gets other
    /// attributes: a script's globals are read through caches, which only know shapes. It costs what a dictionary's
    /// removal does, which makes its index again.
    fn reshapes(self) -> bool {
        self.0.is_wide() && !self.is_dict() && self.len() <= MAX_WIDE
    }

    /// The object holds just `props`, under a shape no other object has: what was cached for the old one is not found again.
    fn reshape(self, mc: &Mutation<'scope>, props: impl Iterator<Item = (SmallStr, Attrs, Slot<'scope>)>) {
        let (keys, slots): (Vec<_>, Vec<_>) = props.map(|(k, a, s)| ((k, a), s)).unzip();
        let to = Shape::rooted(mc, &keys);
        self.0.cells().shape.set(None);
        let store = (slots.len() > INLINE).then(|| Store::reserve(mc, slots.len() - INLINE).gc());
        self.0.cells().store.set(mc.gc_scope(), store);
        for cell in &self.0.cells().inline {
            cell.set(mc, Value::Undefined);
        }
        self.fill(mc, to, slots);
    }

    fn all(self) -> Vec<(SmallStr, Attrs, Slot<'scope>)> {
        (0..self.len()).map(|i| (self.key(i), self.attrs(i), self.slot(i))).collect()
    }

    /// Takes the properties from the dictionary into cells and under a shape again, unless there are too many: one it shares with
    /// other objects when a property more would not make it a dictionary, and else one of its own.
    pub(crate) fn settle(self, mc: &Mutation<'scope>, root: impl Fn() -> Option<ShapeRef<'scope>>) -> bool {
        if self.len() > MAX_WIDE {
            return false;
        }
        let all = self.all();
        self.0.leave_dict();
        if all.len() > MAX_FAST {
            self.reshape(mc, all.into_iter());
            return true;
        }
        self.0.cells().store.set(mc.gc_scope(), None);
        for (k, a, slot) in all {
            self.push(mc, &k, Property::from((slot, a)), &root);
        }
        true
    }

    pub fn replace(self, mc: &Mutation<'scope>, i: usize, prop: Property<'scope>) {
        let attrs = Attrs::from(&prop);
        if self.attrs(i) == attrs {
            return self.set_slot(mc, i, prop.slot);
        }
        if self.reshapes() {
            let mut all = self.all();
            (all[i].1, all[i].2) = (attrs, prop.slot);
            return self.reshape(mc, all.into_iter());
        }
        self.with_dict(mc, |d| {
            d.keys[i].1 = attrs;
            d.slots[i] = prop.slot;
        });
    }

    pub fn remove(self, mc: &Mutation<'scope>, i: usize) {
        if self.reshapes() {
            let mut all = self.all();
            all.remove(i);
            return self.reshape(mc, all.into_iter());
        }
        self.with_dict(mc, |d| {
            let (key, _) = d.keys.remove(i);
            d.slots.remove(i);
            match &mut d.index {
                // Nothing moved: the others are where the index says
                Some(m) if i == d.keys.len() && i > LINEAR => {
                    m.remove(&key);
                }
                _ => d.reindex(),
            }
        });
    }

    pub fn retain(self, mc: &Mutation<'scope>, keep: impl Fn(&str) -> bool) {
        let gone: Vec<usize> = (0..self.len()).filter(|&i| !keep(&self.key(i))).collect();
        if gone.is_empty() {
            return;
        }
        self.with_dict(mc, |d| {
            for &i in gone.iter().rev() {
                d.keys.remove(i);
                d.slots.remove(i);
            }
            d.reindex();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Attrs, Shape, ShapeBrand};
    use crate::{Heap, Mutation};
    use core::num::NonZeroUsize;

    #[test]
    fn transitions_reuse_live_shapes_and_reclaim_dead_branches() {
        Heap::new(NonZeroUsize::MIN, |mut heap| {
            let (parent, held, capacity) = heap.scope(|m| {
                let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), 0) };
                let parent = Shape::empty(&mc);
                let shape = parent.get().get();
                let held = shape.child(&mc, "key", Attrs(0));
                assert_ne!(held.id(), shape.child(&mc, "key", Attrs(1)).id());
                for i in 0..32 {
                    shape.child(&mc, &alloc::format!("branch{i}"), Attrs(0));
                }
                let capacity = shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity();
                (mc.stash::<ShapeBrand>(parent.get()), mc.stash::<ShapeBrand>(held.get()), capacity)
            });
            for generation in 1..=4 {
                heap.collect();
                heap.scope(|m| {
                    let mc = unsafe { Mutation::new(crate::rebrand_ref(&*m), generation) };
                    let shape = mc.fetch(&parent).get();
                    assert_eq!(shape.child(&mc, "key", Attrs(0)).id(), mc.fetch(&held).get().id());
                    let replaced = shape.child(&mc, "key", Attrs(1));
                    assert_eq!(shape.child(&mc, "key", Attrs(1)).id(), replaced.id());
                    assert_eq!(replaced.get().get().attrs(0), Attrs(1));
                    for i in 0..32 {
                        shape.child(&mc, &alloc::format!("branch{generation}-{i}"), Attrs(0));
                    }
                    assert!(shape.side().expect("a shape with transitions has a side").transitions.borrow().capacity() <= capacity);
                });
            }
        });
    }
}
