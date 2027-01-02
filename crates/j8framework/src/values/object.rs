//! Objects.

use super::buffer::{ArgumentsMap, BufferData, ElementKind, ViewData, WindowPtr};
use super::collection::{Collection, Shift};
use super::coroutine::{Coroutine, Reaction, Settled};
use super::function::{Bound, Closure, Native, NativeClosure};
use super::host::HostData;
use super::iterator::{IterKind, IteratorHelper, IteratorState, JointIterator};
use super::primitive::{JsString, JsSymbol, RegExpData};
use super::property::{Property, Slot};
use crate::ValueKind;
use crate::{CellMut, CellRef, Collect, GcSlot, Held, Mutation, ScopeLocal};
use crate::{Key, Value};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::ops::{Deref, DerefMut};

pub type JsObject<'scope> = ScopeLocal<'scope, Object<'scope>>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct ProxyData<'scope> {
    pub target: Option<JsObject<'scope>>,
    pub handler: Option<JsObject<'scope>>,
    pub callable: bool,
    pub constructor: bool,
}

#[derive(Debug, Default, Collect)]
#[collect(no_drop)]
pub enum ObjectKind<'scope> {
    #[default]
    Ordinary,
    Arguments(Option<ArgumentsMap<'scope>>),
    Error(Vec<crate::Captured>),
    Array,
    Function(Closure<'scope>),
    Native(Native),
    Bound(Box<Bound<'scope>>),
    Iterator(IteratorState<'scope>),
    Coroutine(Box<Coroutine<'scope>>),
    Promise {
        state: Settled<'scope>,
        reactions: Vec<Reaction<'scope>>,
        handled: bool,
    },
    Resolver {
        promise: JsObject<'scope>,
        reject: bool,
        done: ScopeLocal<'scope, core::sync::atomic::AtomicBool>,
    },
    RegExp(RegExpData<'scope>),
    Primitive(Value<'scope>),
    Map(Box<Collection<'scope>>),
    Set(Box<Collection<'scope>>),
    CollectionIterator {
        target: Option<JsObject<'scope>>,
        era: Option<JsObject<'scope>>,
        index: usize,
        kind: IterKind,
        set: bool,
    },
    /// See [`Collection`]: what a compaction or clear did to positions, and the era after it
    CollectionEra {
        #[collect(require_static)]
        shift: Shift,
        next: Option<JsObject<'scope>>,
    },
    NativeClosure(NativeClosure<'scope>),
    Proxy(ProxyData<'scope>),
    IteratorHelper(Box<IteratorHelper<'scope>>),
    JointIterator(Box<JointIterator<'scope>>),
    WrappedIterator(crate::IterRecord<'scope>),
    AccessorPair {
        get: Option<JsObject<'scope>>,
        set: Option<JsObject<'scope>>,
    },
    AsyncFromSyncIterator(crate::IterRecord<'scope>),
    ArrayBuffer(Box<BufferData>),
    Date(f64),
    DisposeStack(Box<crate::DisposeStack<'scope>>),
    /// Of `JSON.rawJSON`
    RawJson,
    Host(HostData<'scope>),
    /// A host object that has no properties and refuses to be given or to lose any, as structs and arrays of WebAssembly do
    Opaque(HostData<'scope>),
    ModuleNamespace(Vec<(JsString<'scope>, crate::ResolvedBinding<'scope>)>),
    WeakRef(crate::WeakTarget<'scope>),
    FinalizationRegistry {
        cleanup: Value<'scope>,
        cells: Vec<crate::RegistryCell<'scope>>,
    },
    RegExpStringIterator {
        matcher: JsObject<'scope>,
        string: JsString<'scope>,
        global: bool,
        unicode: bool,
        done: bool,
    },
    TypedArray(ElementKind, ViewData<'scope>),
    DataView(ViewData<'scope>),
    /// It holds the realm; so does the slot of a wrapped function, with an object of this kind that script does not see.
    ShadowRealm(ScopeLocal<'scope, crate::Context<'scope>>),
}

impl ObjectKind<'_> {
    pub(crate) fn has_ordinary_properties(&self) -> bool {
        !(matches!(self, ObjectKind::Proxy(_) | ObjectKind::Array | ObjectKind::TypedArray(..) | ObjectKind::ModuleNamespace(_) | ObjectKind::Opaque(_) | ObjectKind::Arguments(_))
            || matches!(self, ObjectKind::Primitive(v) if matches!(v.kind(), ValueKind::String(_))))
    }

    pub fn is_callable(&self) -> bool {
        matches!(
            self,
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) | ObjectKind::Resolver { .. } | ObjectKind::NativeClosure(_) | ObjectKind::Proxy(ProxyData { callable: true, .. })
        )
    }
}

#[derive(Collect)]
#[collect(no_drop)]
#[expect(clippy::box_collection, reason = "boxed so an empty one is a single pointer (a Vec itself is three words)")]
pub struct Few<T>(Option<Box<Vec<T>>>);

impl<T> Default for Few<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> core::ops::Deref for Few<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.0.as_deref().map_or(&[], |v| v)
    }
}

impl<T> core::ops::DerefMut for Few<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.0.as_deref_mut().map_or(&mut [], |v| v)
    }
}

impl<T> Few<T> {
    pub fn push(&mut self, t: T) {
        self.0.get_or_insert_default().push(t);
    }

    pub fn remove(&mut self, i: usize) -> T {
        self.0.as_mut().expect("an index into a non-empty list").remove(i)
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        if let Some(v) = &mut self.0 {
            v.retain(keep);
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        self.0.as_mut()?.pop()
    }
}

impl<T> From<Vec<T>> for Few<T> {
    fn from(v: Vec<T>) -> Self {
        Self((!v.is_empty()).then(|| Box::new(v)))
    }
}

#[derive(Default)]
pub struct ObjectData<'scope> {
    pub kind: ObjectKind<'scope>,
    pub capacity: usize,
    pub elements: Vec<Value<'scope>>,
    pub symbols: Few<(JsSymbol<'scope>, Property<'scope>)>,
    pub proto: Option<JsObject<'scope>>,
    pub sparse_length: u32,
    pub non_extensible: bool,
    pub length_readonly: bool,
}

impl<'scope> ObjectData<'scope> {
    pub fn ordinary(mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>, capacity: usize) -> JsObject<'scope> {
        mc.alloc(Object {
            proto: GcSlot::from(proto),
            extra: GcSlot::default(),
            props: crate::Cells::with_capacity(mc, capacity),
            elements: Object::marked(Class::ORDINARY | Class::PLAIN | Class::UNIT_ORDINARY),
        })
    }

    pub fn alloc(self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        let Self { kind, capacity, elements, symbols, proto, sparse_length, non_extensible, length_readonly } = self;
        let state = ObjectState { kind, symbols };
        let unit = Class::unit(&state);
        let class = Class::of(&state.kind) | unit.unwrap_or(0) | if state.symbols.is_empty() { 0 } else { Class::SYMBOLS };
        let fast = Fast::of(&state.kind);
        let called = if matches!(fast, Fast::None) { 0 } else { Object::FLAG_FAST };
        let (extra, flags) = match (unit, fast) {
            (Some(_), Fast::None) => (None, 0),
            (Some(_), fast) => (Some(Fast::bare(mc.alloc(fast))), called),
            (None, fast) => (Some(fast.with(mc, Data { rare: GcSlot::default(), state: Held::new(mc, state) })), called | Object::FLAG_DATA),
        };
        let o = mc.alloc(Object { proto: GcSlot::from(proto), extra: GcSlot::from(extra), props: crate::Cells::with_capacity(mc, capacity), elements: Object::marked(class) });
        o.elements.marks.non_extensible.set(non_extensible);
        o.elements.marks.length_readonly.set(length_readonly);
        o.mark(flags);
        if sparse_length != 0 {
            o.set_sparse_length(mc, sparse_length);
        }
        if !elements.is_empty() {
            o.elements.replace(mc, &elements);
        }
        o
    }
}

#[derive(Default, Collect)]
pub struct ObjectState<'scope> {
    pub kind: ObjectKind<'scope>,
    pub symbols: Few<(JsSymbol<'scope>, Property<'scope>)>,
}

impl<'scope> ObjectState<'scope> {
    pub fn get_own_symbol(&self, key: JsSymbol<'scope>) -> Option<Property<'scope>> {
        self.symbols.iter().find_map(|&(k, p)| ScopeLocal::ptr_eq(k, key).then_some(p))
    }

    pub fn define_symbol(&mut self, key: JsSymbol<'scope>, prop: Property<'scope>) {
        match self.symbols.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
            Some((_, p)) => *p = prop,
            None => self.symbols.push((key, prop)),
        }
    }
}

impl fmt::Debug for ObjectState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            ObjectKind::Ordinary | ObjectKind::RawJson | ObjectKind::Arguments(_) | ObjectKind::AccessorPair { .. } | ObjectKind::CollectionEra { .. } => "Object",
            ObjectKind::Error(_) => "Error",
            ObjectKind::Array => "Array",
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) | ObjectKind::Resolver { .. } | ObjectKind::NativeClosure(_) => "Function",
            ObjectKind::Proxy(_) => "Proxy",
            ObjectKind::ArrayBuffer(_) => "ArrayBuffer",
            ObjectKind::Date(_) => "Date",
            ObjectKind::DisposeStack(_) => "DisposableStack",
            ObjectKind::Host(_) | ObjectKind::Opaque(_) => "Host",
            ObjectKind::ModuleNamespace(_) => "Module",
            ObjectKind::WeakRef(_) => "WeakRef",
            ObjectKind::FinalizationRegistry { .. } => "FinalizationRegistry",
            ObjectKind::RegExpStringIterator { .. } => "RegExp String Iterator",
            ObjectKind::TypedArray(..) => "TypedArray",
            ObjectKind::DataView(_) => "DataView",
            ObjectKind::Iterator(_)
            | ObjectKind::CollectionIterator { .. }
            | ObjectKind::IteratorHelper(_)
            | ObjectKind::JointIterator(_)
            | ObjectKind::WrappedIterator(_)
            | ObjectKind::AsyncFromSyncIterator(_) => "Iterator",
            ObjectKind::Coroutine(_) => "Generator",
            ObjectKind::Promise { .. } => "Promise",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Primitive(_) => "Primitive",
            ObjectKind::Map(_) => "Map",
            ObjectKind::Set(_) => "Set",
            ObjectKind::ShadowRealm(_) => "ShadowRealm",
        };
        f.write_str(kind)
    }
}

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct RegExpShared<'scope>(ScopeLocal<'scope, Fast<'scope>>);

/// A typed array without the way through its buffer.
#[derive(Clone, Copy, Collect)]
#[collect(require_static)]
#[repr(C)]
pub(crate) struct TypedView {
    pub(crate) kind: ElementKind,
    /// Its elements are `1 << shift` bytes.
    shift: u8,
    /// It is as long as the buffer has room, which is asked of the buffer.
    tracks: bool,
    window: WindowPtr,
    /// Where it starts in the buffer, in bytes.
    offset: usize,
    /// How many elements it has as long as they are in the buffer; none when it `tracks` that.
    length: usize,
}

impl TypedView {
    pub(crate) const KIND: usize = core::mem::offset_of!(TypedView, kind);
    pub(crate) const SHIFT: usize = core::mem::offset_of!(TypedView, shift);
    pub(crate) const TRACKS: usize = core::mem::offset_of!(TypedView, tracks);
    pub(crate) const WINDOW: usize = core::mem::offset_of!(TypedView, window);
    pub(crate) const OFFSET: usize = core::mem::offset_of!(TypedView, offset);
    pub(crate) const LENGTH: usize = core::mem::offset_of!(TypedView, length);

    fn of(kind: ElementKind, view: &ViewData<'_>) -> Option<Self> {
        let buffer = view.buffer.get().try_borrow()?;
        let ObjectKind::ArrayBuffer(b) = &buffer.kind else { return None };
        #[expect(clippy::cast_possible_truncation, reason = "at most 3")]
        let shift = kind.size().trailing_zeros() as u8;
        Some(Self { kind, shift, tracks: view.length.is_none(), window: b.window(), offset: view.offset, length: view.length.unwrap_or(0) })
    }

    /// How many elements it has; `None` when that is to be asked of the buffer.
    #[inline]
    fn count(&self) -> Option<usize> {
        // SAFETY: as in `at`
        let window = unsafe { self.window.get() };
        (!self.tracks && self.offset + (self.length << self.shift) <= window.len(false)).then_some(self.length)
    }

    /// Where element `i` is, when it is one that can be read, or else written.
    #[inline]
    pub(crate) fn at(&self, i: usize, write: bool) -> Option<*mut u8> {
        // SAFETY: the typed array keeps its buffer, and that the window
        let window = unsafe { self.window.get() };
        let size = self.kind.size();
        // The length was checked with the buffer's when the typed array was made: neither overflows
        if i >= self.length || self.offset + self.length * size > window.len(write) {
            return None;
        }
        // SAFETY: the window tells how many bytes there are
        Some(unsafe { window.bytes().add(self.offset + i * size) })
    }
}

/// What machine code looks at to call an object or to reach into a typed array, and the body of a regular expression.
#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
#[repr(C, u8)]
enum Fast<'scope> {
    Closure(Closure<'scope>),
    Native(Native),
    RegExp(RegExpData<'scope>),
    None,
    Typed(TypedView),
}

impl<'scope> Fast<'scope> {
    const NONE_TAG: u8 = 3;

    /// Puts `rest` on the heap behind this, or behind the tag alone when it is `None`.
    fn with<T: crate::Trace + 'scope>(self, mc: &Mutation<'scope>, rest: T) -> ScopeLocal<'scope, Bare> {
        match self {
            Self::None => Self::bare(mc.alloc(Side { fast: Bare(Self::NONE_TAG), rest })),
            fast => Self::bare(mc.alloc(Side { fast, rest })),
        }
    }

    fn bare<T: crate::Trace>(p: ScopeLocal<'scope, T>) -> ScopeLocal<'scope, Bare> {
        // SAFETY: what is asked of it starts with a tag, and the header before it says what is there
        unsafe { p.cast() }
    }

    fn of(kind: &ObjectKind<'scope>) -> Self {
        match kind {
            ObjectKind::Function(c) => Self::Closure(*c),
            ObjectKind::Native(n) => Self::Native(*n),
            ObjectKind::RegExp(r) => Self::RegExp(*r),
            ObjectKind::TypedArray(kind, view) => TypedView::of(*kind, view).map_or(Self::None, Self::Typed),
            _ => Self::None,
        }
    }
}

/// What `Object::extra` leads to when nothing is called: the tag of a [`Fast::None`] and no room for more.
#[repr(C, align(8))]
struct Bare(u8);

// Written out so that `NO_EDGES` stays false: a slot of this type leads to more, which the collector is to look at
unsafe impl crate::Trace for Bare {
    fn trace(&self, _: &mut crate::Tracer<'_>) {}

    fn relocate(&mut self, _: &mut crate::Tracer<'_>) {}
}

/// What few objects have beside them. It starts with a [`Fast`] or, for less room, as one does, so that machine code reads all alike.
#[repr(C)]
struct Side<F, T> {
    fast: F,
    rest: T,
}

unsafe impl<F: crate::Trace, T: crate::Trace> crate::Trace for Side<F, T> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.fast.trace(t);
        self.rest.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.fast.relocate(t);
        self.rest.relocate(t);
    }
}

#[derive(Default, Collect)]
#[collect(no_drop)]
struct Rare<'scope> {
    /// The shape that the objects whose prototype this is start from
    shape_root: crate::HandleSlot<'scope, crate::Shape<'scope>>,
    /// An array's length when its elements end before it, or how far indices go that are among the properties
    sparse_length: crate::IsoCell<u32>,
    /// How often its dictionary was searched for a name that an instruction has, and how often it had a shape again
    searched: crate::IsoCell<u32>,
    settled: crate::IsoCell<u32>,
}

impl Rare<'_> {
    /// The same for another place.
    fn again(&self) -> Self {
        let same = |c: &crate::IsoCell<u32>| crate::IsoCell::new(c.get());
        Self { shape_root: self.shape_root.get().into(), sparse_length: same(&self.sparse_length), searched: same(&self.searched), settled: same(&self.settled) }
    }
}

/// The state of an object of a kind that has one.
#[derive(Collect)]
struct Data<'scope> {
    /// By itself, since the object may come to need it while its state is borrowed
    rare: GcSlot<'scope, Side<Bare, Rare<'scope>>>,
    state: Held<ObjectState<'scope>>,
}

const _: () = {
    assert!(core::mem::offset_of!(Side<Bare, Rare<'static>>, rest) == size_of::<Bare>() && core::mem::offset_of!(Side<Fast<'static>, Rare<'static>>, rest) == size_of::<Fast<'static>>());
    assert!(core::mem::offset_of!(Side<Bare, Data<'static>>, rest) == size_of::<Bare>() && core::mem::offset_of!(Side<Fast<'static>, Data<'static>>, rest) == size_of::<Fast<'static>>());
};

struct Class;

impl Class {
    const ARRAY: u8 = 1;
    const ORDINARY: u8 = 1 << 1;
    const PLAIN: u8 = 1 << 2;
    const CALLABLE: u8 = 1 << 3;
    const SYMBOLS: u8 = 1 << 6;
    const WIDE: u8 = 1 << 7;
    const UNIT_SHIFT: u32 = 4;
    const UNIT_MASK: u8 = 0b11 << Self::UNIT_SHIFT;
    const UNIT_ORDINARY: u8 = 1 << Self::UNIT_SHIFT;
    const UNIT_ERROR: u8 = 2 << Self::UNIT_SHIFT;
    const UNIT_DERIVED: u8 = 3 << Self::UNIT_SHIFT;

    fn unit(state: &ObjectState<'_>) -> Option<u8> {
        if !state.symbols.is_empty() {
            return None;
        }
        match &state.kind {
            ObjectKind::Ordinary => Some(Self::UNIT_ORDINARY),
            ObjectKind::Error(frames) if frames.is_empty() => Some(Self::UNIT_ERROR),
            ObjectKind::Array | ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::RegExp(_) => Some(Self::UNIT_DERIVED),
            _ => None,
        }
    }

    fn unit_state(class: u8, fast: Fast<'_>) -> ObjectState<'_> {
        let kind = match (class & Self::UNIT_MASK, fast) {
            (Self::UNIT_ERROR, _) => ObjectKind::Error(Vec::new()),
            (Self::UNIT_DERIVED, Fast::Closure(c)) => ObjectKind::Function(c),
            (Self::UNIT_DERIVED, Fast::Native(n)) => ObjectKind::Native(n),
            (Self::UNIT_DERIVED, Fast::RegExp(r)) => ObjectKind::RegExp(r),
            (Self::UNIT_DERIVED, Fast::None) => ObjectKind::Array,
            _ => ObjectKind::Ordinary,
        };
        ObjectState { kind, ..ObjectState::default() }
    }

    fn of(kind: &ObjectKind<'_>) -> u8 {
        let bit = |b: bool, v: u8| if b { v } else { 0 };
        bit(matches!(kind, ObjectKind::Array), Self::ARRAY)
            | bit(kind.has_ordinary_properties(), Self::ORDINARY)
            | bit(!matches!(kind, ObjectKind::Proxy(_) | ObjectKind::TypedArray(..) | ObjectKind::ModuleNamespace(_) | ObjectKind::Opaque(_)), Self::PLAIN)
            | bit(kind.is_callable(), Self::CALLABLE)
    }
}

#[crate::heap]
#[repr(C)]
pub struct Object<'scope> {
    #[mutable(set = write_proto)]
    proto: Option<JsObject<'scope>>,
    /// A `Fast`, or a `Side` of a `Fast` (`FLAG_FAST`) or a `Bare` and a `Data` (`FLAG_DATA`) or a `Rare`
    extra: GcSlot<'scope, Bare>,
    props: crate::Cells<'scope>,
    elements: crate::ValueArray<'scope>,
}

// Everything on the heap leads back to an object, so this is where proving `Send` and `Sync` of any of it ends: left to the compiler, each proof walks
// the whole graph of types again, which took it minutes. The fields are checked below, as it would.
unsafe impl Send for Object<'_> {}

unsafe impl Sync for Object<'_> {}

const _: () = {
    const fn shared<'scope, T: Send + Sync>(_: for<'o> fn(&'o Object<'scope>) -> &'o T) {}
    shared(|o| &o.proto);
    shared(|o| &o.extra);
    shared(|o| &o.props);
    shared(|o| &o.elements);
    const fn beside<'scope, T: Send + Sync>(_: for<'o> fn(&'o Rare<'scope>, &'o Data<'scope>) -> &'o T) {}
    beside(|r, _| &r.shape_root);
    beside(|r, _| &r.sparse_length);
    beside(|_, d| &d.rare);
    beside(|_, d| &d.state);
};

const _: () = assert!(!core::mem::needs_drop::<Object<'static>>(), "objects need no destructor: sweeping skips them");

const _: () = assert!(core::mem::size_of::<Object<'static>>() == 144);

const _: () = assert!(core::mem::offset_of!(Object<'static>, proto) == 0);

const _: () = assert!(core::mem::offset_of!(Object<'static>, elements) == 120);

const _: () = assert!(Class::ARRAY == 1, "compiled code tests the array bit as bit 32 of the word at the length");

impl fmt::Debug for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.props().entries().into_iter().map(|(k, _)| k).filter(|k| !crate::PrivateKey::is(k))).finish()?;
        match self.try_borrow() {
            Some(o) => fmt::Debug::fmt(&*o, f),
            None => f.write_str("<borrowed>"),
        }
    }
}

pub struct ObjRef<'a, 'scope> {
    obj: &'a Object<'scope>,
    data: core::cell::OnceCell<StateRef<'a, 'scope>>,
}

enum StateRef<'a, 'scope> {
    Cell(CellRef<'a, ObjectState<'scope>>),
    Unit(core::mem::ManuallyDrop<ObjectState<'scope>>),
}

impl<'scope> Deref for ObjRef<'_, 'scope> {
    type Target = ObjectState<'scope>;

    fn deref(&self) -> &ObjectState<'scope> {
        match self.data.get_or_init(|| self.obj.state_ref().expect("object state already mutably borrowed")) {
            StateRef::Cell(c) => c,
            StateRef::Unit(u) => u,
        }
    }
}

pub struct ObjMut<'a, 'scope> {
    obj: &'a Object<'scope>,
    mc: &'a Mutation<'scope>,
    data: core::cell::OnceCell<CellMut<'a, ObjectState<'scope>>>,
}

impl<'scope> ObjMut<'_, 'scope> {
    fn cell(&self) -> &CellMut<'_, ObjectState<'scope>> {
        self.data.get_or_init(|| self.obj.state_mut(self.mc).expect("object state already borrowed"))
    }
}

impl<'scope> Deref for ObjMut<'_, 'scope> {
    type Target = ObjectState<'scope>;

    fn deref(&self) -> &ObjectState<'scope> {
        self.cell()
    }
}

impl<'scope> DerefMut for ObjMut<'_, 'scope> {
    fn deref_mut(&mut self) -> &mut ObjectState<'scope> {
        self.cell();
        self.data.get_mut().expect("just borrowed")
    }
}

impl Drop for ObjMut<'_, '_> {
    fn drop(&mut self) {
        if let Some(d) = self.data.take() {
            let old = self.obj.class();
            let new = Class::of(&d.kind) | (old & Class::WIDE) | if d.symbols.is_empty() { 0 } else { Class::SYMBOLS };
            self.obj.elements.marks.class.set(new);
            if (old ^ new) & !(Class::WIDE | Class::SYMBOLS) != 0 {
                self.obj.bump_if_watched();
            }
            let fast = Fast::of(&d.kind);
            drop(d);
            self.obj.set_fast(self.mc, fast);
        }
    }
}

impl<'a, 'scope> ObjRef<'a, 'scope> {
    pub fn object(&self) -> &'a Object<'scope> {
        self.obj
    }
}

impl<'a, 'scope> ObjMut<'a, 'scope> {
    pub fn object(&self) -> &'a Object<'scope> {
        self.obj
    }
}

impl<'scope> ObjRef<'_, 'scope> {
    pub(crate) fn own_slot(&self, mc: &Mutation<'scope>, key: Key<'_, 'scope>) -> Option<Property<'scope>> {
        match key {
            Key::Str(k) => self.obj.own_str(mc, k),
            Key::Sym(s) => self.get_own_symbol(s),
        }
    }
}

impl<'scope> ObjMut<'_, 'scope> {
    pub fn store(&mut self, key: Key<'_, 'scope>, prop: Property<'scope>) {
        match key {
            Key::Sym(s) => self.deref_mut().define_symbol(s, prop),
            Key::Str(k) => self.obj.store_str(self.mc, k, prop),
        }
    }

    pub(crate) fn unstore(&mut self, key: Key<'_, 'scope>) {
        match key {
            Key::Sym(s) => self.deref_mut().symbols.retain(|(k, _)| !ScopeLocal::ptr_eq(*k, s)),
            Key::Str(k) => self.obj.unstore_str(self.mc, k),
        }
    }

    pub(crate) fn ordinary_put(&mut self, key: Key<'_, 'scope>, value: Value<'scope>) -> Option<bool> {
        if !self.obj.has_ordinary_properties() {
            return None;
        }
        match key {
            Key::Str(k) => self.obj.put_str(self.mc, k, value),
            Key::Sym(s) => {
                let non_extensible = self.obj.non_extensible();
                let d: &mut ObjectState<'scope> = self;
                match d.symbols.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, s)).map(|(_, p)| (p.writable, &mut p.slot)) {
                    Some((true, Slot::Data(v))) => {
                        *v = value;
                        Some(true)
                    }
                    Some((false, Slot::Data(_))) => Some(false),
                    Some(_) => None,
                    None if non_extensible => Some(false),
                    None => {
                        d.define_symbol(s, Property::data(value));
                        Some(true)
                    }
                }
            }
        }
    }
}

impl<'scope> Object<'scope> {
    pub(crate) const PROTO_OFFSET: usize = core::mem::offset_of!(Object<'static>, proto);
    pub(crate) const CALL_OFFSET: usize = core::mem::offset_of!(Object<'static>, extra);
    pub(crate) const PROPS_OFFSET: usize = core::mem::offset_of!(Object<'static>, props);
    pub(crate) const PLAIN_BIT: u8 = Class::PLAIN;
    pub(crate) const ARRAY_BIT: u8 = Class::ARRAY;
    pub const FAST_NATIVE_TAG: u8 = 1;
    pub const FAST_NATIVE_FN: usize = 8;
    pub(crate) const FAST_TYPED_TAG: u8 = 4;

    pub fn borrow(&self) -> ObjRef<'_, 'scope> {
        ObjRef { obj: self, data: core::cell::OnceCell::new() }
    }

    pub fn try_borrow(&self) -> Option<ObjRef<'_, 'scope>> {
        let r = self.borrow();
        let _ = r.data.set(self.state_ref()?);
        Some(r)
    }

    fn state_ref(&self) -> Option<StateRef<'_, 'scope>> {
        match self.data() {
            Some(data) => data.state.try_borrow().map(StateRef::Cell),
            None => Some(StateRef::Unit(core::mem::ManuallyDrop::new(Class::unit_state(self.class(), self.fast())))),
        }
    }

    fn state_mut(&self, mc: &Mutation<'scope>) -> Option<CellMut<'_, ObjectState<'scope>>> {
        let (state, rare) = match self.data() {
            Some(data) if data.state.is_current(mc) => return data.state.try_borrow_mut(mc),
            Some(data) => (data.state.renew(mc)?, data.rare.get()),
            None => (Held::new(mc, Class::unit_state(self.class(), self.fast())), self.rare().map(|r| mc.alloc(Side { fast: Bare(Fast::NONE_TAG), rest: r.again() }))),
        };
        self.extra.set(mc.gc_scope(), Some(self.fast().with(mc, Data { rare: GcSlot::from(rare), state })));
        self.mark(Self::FLAG_DATA);
        self.data()?.state.try_borrow_mut(mc)
    }

    /// Makes `fast` what is called, once the state was written that says so.
    fn set_fast(&self, mc: &Mutation<'scope>, fast: Fast<'scope>) {
        let Some(p) = self.extra.get() else { return };
        if self.flags() & Self::FLAG_FAST != 0 {
            debug_assert!(self.data().is_none_or(|d| d.state.is_current(mc)), "written without a barrier, so only while no collection looks at the block");
            // SAFETY: the flag says that there is a `Fast`. It is of this generation as the state beside it is, so no collection looks at it, and nothing keeps a reference
            unsafe { p.as_ptr().cast_mut().cast::<Fast<'scope>>().write(fast) };
        } else if !matches!(fast, Fast::None)
            && let Some(data) = self.data()
            && let Some(state) = data.state.renew(mc)
        {
            self.extra.set(mc.gc_scope(), Some(fast.with(mc, Data { rare: GcSlot::from(data.rare.get()), state })));
            self.mark(Self::FLAG_FAST);
        }
    }

    /// What is behind the `Fast` or `Bare` at the start of `extra`.
    ///
    /// # Safety
    /// There is a `T`.
    #[inline]
    unsafe fn beside<T>(&self) -> Option<&'scope T> {
        let at = if self.flags() & Self::FLAG_FAST == 0 { size_of::<Bare>() } else { size_of::<Fast<'scope>>() };
        self.extra.get().map(|p| unsafe { &*p.as_ptr().byte_add(at).cast::<T>() })
    }

    #[inline]
    fn data(&self) -> Option<&'scope Data<'scope>> {
        // SAFETY: the flag says so
        if self.has_data() { unsafe { self.beside() } } else { None }
    }

    #[inline]
    fn rare(&self) -> Option<&'scope Rare<'scope>> {
        if self.flags() & Self::FLAG_RARE == 0 {
            return None;
        }
        match self.data() {
            Some(data) => data.rare.get().map(|r| &r.get().rest),
            // SAFETY: the flag says so
            None => unsafe { self.beside() },
        }
    }

    fn rare_or_new(&self, mc: &Mutation<'scope>) -> &'scope Rare<'scope> {
        if self.flags() & Self::FLAG_RARE == 0 {
            match self.data() {
                Some(data) => data.rare.set(mc.gc_scope(), Some(mc.alloc(Side { fast: Bare(Fast::NONE_TAG), rest: Rare::default() }))),
                None => self.extra.set(mc.gc_scope(), Some(self.fast().with(mc, Rare::default()))),
            }
            self.mark(Self::FLAG_RARE);
        }
        self.rare().expect("just made")
    }

    pub fn borrow_mut<'a>(&'a self, mc: &'a Mutation<'scope>) -> ObjMut<'a, 'scope> {
        ObjMut { obj: self, mc, data: core::cell::OnceCell::new() }
    }

    #[inline]
    fn fast(&self) -> Fast<'scope> {
        self.fast_ref().map_or(Fast::None, |f| *f)
    }

    #[inline]
    fn fast_ref(&self) -> Option<&'scope Fast<'scope>> {
        if self.flags() & Self::FLAG_FAST == 0 {
            return None;
        }
        // SAFETY: the flag says so
        self.extra.get().map(|p| unsafe { p.cast::<Fast<'scope>>() }.get())
    }

    #[inline]
    pub fn native(&self) -> Option<Native> {
        match self.fast_ref()? {
            Fast::Native(n) => Some(*n),
            _ => None,
        }
    }

    #[inline]
    pub fn regexp(&self) -> Option<RegExpData<'scope>> {
        match self.fast_ref()? {
            Fast::RegExp(r) => Some(*r),
            _ => None,
        }
    }

    /// The kind of the elements of a typed array.
    pub fn element_kind(&self) -> Option<ElementKind> {
        if self.is_plain() {
            return None;
        }
        if let Some(view) = self.typed_view() {
            return Some(view.kind);
        }
        if let ObjectKind::TypedArray(kind, _) = self.borrow().kind { Some(kind) } else { None }
    }

    /// The elements of a typed array; `None` also of one that has to be asked itself.
    /// The length of a typed array as far as that can be told without its buffer.
    #[inline]
    pub fn typed_length(&self) -> Option<usize> {
        self.typed_view()?.count()
    }

    #[inline]
    pub(crate) fn typed_view(&self) -> Option<&'scope TypedView> {
        match self.fast_ref()? {
            Fast::Typed(t) => Some(t),
            _ => None,
        }
    }

    #[inline]
    pub fn has_symbols(&self) -> bool {
        self.class() & Class::SYMBOLS != 0
    }

    #[inline]
    pub fn closure(&self) -> Option<Closure<'scope>> {
        match self.fast_ref()? {
            Fast::Closure(c) => Some(*c),
            _ => None,
        }
    }

    pub fn set_proto(&self, mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>) {
        self.write_proto(mc, proto);
        self.bump_if_watched();
    }

    #[inline]
    pub fn props(&self) -> crate::Props<'_, 'scope> {
        crate::Props(self)
    }

    #[inline]
    pub(crate) fn cells(&self) -> &crate::Cells<'scope> {
        &self.props
    }

    #[inline]
    pub(crate) fn in_dict(&self) -> bool {
        self.flags() & Self::FLAG_DICT != 0
    }

    pub(crate) fn enter_dict(&self) {
        self.mark(Self::FLAG_DICT);
    }

    pub(crate) fn leave_dict(&self) {
        self.elements.marks.flags.set(self.flags() & !Self::FLAG_DICT);
    }

    /// Tells that an instruction looks for a name it has in the object, an ordinary one, and nothing remembers where that is.
    /// A dictionary that is searched like this more than a few times becomes a shape, which caches know: most often it is that
    /// of a prototype with many methods, or of an object that lost a property. The next property it gets or loses makes it a
    /// dictionary again, and after some of these turns it stays one.
    pub fn settle(&self, mc: &Mutation<'scope>) {
        const TURNS: u32 = 8;
        const SEARCHES: u32 = 4;
        if !self.in_dict() || !self.is_plain() {
            return;
        }
        let rare = self.rare_or_new(mc);
        if rare.settled.get() >= TURNS {
            return;
        }
        let searched = rare.searched.get() + 1;
        rare.searched.set(searched);
        // What it takes goes by the number of properties
        if searched < SEARCHES.max(u32::try_from(self.props().len() / 8).unwrap_or(u32::MAX)) {
            return;
        }
        let proto = self.proto();
        if self.props().settle(mc, || proto.map(|p| p.get().root_shape(mc))) {
            rare.searched.set(0);
            rare.settled.set(rare.settled.get() + 1);
        } else {
            rare.settled.set(TURNS);
        }
    }

    #[inline]
    pub fn elements(&self) -> &crate::ValueArray<'scope> {
        &self.elements
    }

    const FLAG_DIGIT: u8 = 1;
    const FLAG_WATCHED: u8 = 2;
    const FLAG_FAST: u8 = 4;
    const FLAG_DATA: u8 = 8;
    pub(crate) const FLAG_DICT: u8 = 16;
    pub(crate) const FLAG_SPARSE: u8 = 32;
    const FLAG_RARE: u8 = 64;
    pub(crate) const ELEMENTS_OFFSET: usize = core::mem::offset_of!(Object<'static>, elements);

    fn marked(class: u8) -> crate::ValueArray<'scope> {
        let elements = crate::ValueArray::default();
        elements.marks.class.set(class);
        elements
    }

    fn flags(&self) -> u8 {
        self.elements.marks.flags.get()
    }

    fn mark(&self, flags: u8) {
        self.elements.marks.flags.set(self.flags() | flags);
    }

    #[inline]
    pub fn non_extensible(&self) -> bool {
        self.elements.marks.non_extensible.get()
    }

    pub fn set_non_extensible(&self, v: bool) {
        self.elements.marks.non_extensible.set(v);
    }

    #[inline]
    pub fn length_readonly(&self) -> bool {
        self.elements.marks.length_readonly.get()
    }

    pub fn set_length_readonly(&self, v: bool) {
        self.elements.marks.length_readonly.set(v);
    }

    #[inline]
    pub fn sparse_length(&self) -> u32 {
        if self.flags() & Self::FLAG_SPARSE == 0 { 0 } else { self.rare().map_or(0, |r| r.sparse_length.get()) }
    }

    fn set_sparse_length(&self, mc: &Mutation<'scope>, n: u32) {
        let old = self.sparse_length();
        if n == old {
            return;
        }
        self.rare_or_new(mc).sparse_length.set(n);
        self.elements.marks.flags.set(self.flags() & !Self::FLAG_SPARSE | if n == 0 { 0 } else { Self::FLAG_SPARSE });
        if (old == 0) != (n == 0) {
            self.bump_if_watched();
        }
    }

    pub(crate) fn digit_keys(&self) -> bool {
        self.flags() & Self::FLAG_DIGIT != 0
    }

    pub fn watched(&self) -> bool {
        self.flags() & Self::FLAG_WATCHED != 0
    }

    pub(crate) fn mark_watched(&self) {
        self.mark(Self::FLAG_WATCHED);
    }

    fn note_digit(&self) {
        if self.flags() & Self::FLAG_DIGIT == 0 {
            self.mark(Self::FLAG_DIGIT);
            self.bump_if_watched();
        }
    }

    fn bump_if_watched(&self) {
        if self.watched() {
            crate::bump_indexed();
        }
    }

    pub(crate) fn anchors_plain_arrays(&self, root: JsObject<'scope>) -> bool {
        let quiet = |o: &Object<'scope>| o.sparse_length() == 0 && !o.digit_keys();
        self.is_array() && quiet(self) && self.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, root)) && root.has_ordinary_properties() && quiet(&root) && root.proto().is_none()
    }

    fn class(&self) -> u8 {
        self.elements.marks.class.get()
    }

    #[inline]
    pub fn is_array(&self) -> bool {
        self.class() & Class::ARRAY != 0
    }

    /// Whether its properties are those it was given, and in `props`: no elements, no characters, no traps.
    #[inline]
    pub fn has_ordinary_properties(&self) -> bool {
        self.class() & Class::ORDINARY != 0
    }

    #[inline]
    pub fn is_plain(&self) -> bool {
        self.class() & Class::PLAIN != 0
    }

    #[inline]
    pub fn is_callable(&self) -> bool {
        self.class() & Class::CALLABLE != 0
    }

    /// Whether it is of a kind that has data of its own, as one made of a primitive is.
    #[inline]
    pub(crate) fn has_data(&self) -> bool {
        self.flags() & Self::FLAG_DATA != 0
    }

    fn raise_sparse_length(&self, mc: &Mutation<'scope>, n: u32) {
        self.set_sparse_length(mc, self.sparse_length().max(n));
    }

    pub fn array_length(&self) -> Option<u32> {
        self.is_array().then(|| u32::try_from(self.elements.len()).unwrap_or(u32::MAX).max(self.sparse_length()))
    }

    pub(crate) fn write_index(&self, mc: &Mutation<'scope>, i: u32, value: Value<'scope>) -> bool {
        if !self.is_array() {
            return false;
        }
        let (at, n) = (i as usize, self.elements.len());
        if at < n {
            self.elements.set(mc, at, value);
            return true;
        }
        if at == n && self.can_append(i) {
            self.elements.push(mc, value);
            return true;
        }
        false
    }

    pub fn fill_index(&self, mc: &Mutation<'scope>, from: u32, to: u32, value: Value<'scope>) -> bool {
        let n = self.elements.len();
        if !self.is_array() || from as usize > n || to == u32::MAX {
            return false;
        }
        if to as usize > n && !self.can_append(u32::try_from(n).unwrap_or(u32::MAX)) {
            return false;
        }
        self.elements.fill(mc, from as usize, to as usize, value);
        true
    }

    fn can_append(&self, i: u32) -> bool {
        !self.non_extensible() && !self.length_readonly() && (self.sparse_length() <= i || !self.digit_keys()) && self.no_indexed_protos()
    }

    /// Whether every index past the elements reads as undefined: nothing is there, neither here nor on a prototype.
    pub fn reads_nothing_past_elements(&self) -> bool {
        self.is_array() && !self.digit_keys() && self.no_indexed_protos()
    }

    pub fn no_indexed_protos(&self) -> bool {
        let mut cur = self.proto();
        while let Some(p) = cur {
            let indexed = if p.is_array() {
                !p.elements.is_empty()
            } else if p.has_ordinary_properties() {
                false
            } else {
                !matches!(p.borrow().kind, ObjectKind::Arguments(_))
            };
            if indexed || p.sparse_length() > 0 || p.digit_keys() {
                return false;
            }
            cur = p.proto();
        }
        true
    }

    pub fn spill(&self, mc: &Mutation<'scope>, from: usize) {
        let n = self.elements.len();
        if !self.is_array() || from >= n {
            return;
        }
        let moved: Vec<Value<'scope>> = (from..n).map(|i| self.elements.get(i).unwrap_or_default()).collect();
        self.elements.truncate(mc, from);
        for (i, v) in (from..).zip(moved) {
            self.push_prop(mc, &alloc::format!("{i}"), Property::data(v));
        }
        self.raise_sparse_length(mc, u32::try_from(n).unwrap_or(u32::MAX));
    }

    /// The indices from `n` on that may be stored as properties, when they are few: each is looked up and removed by itself.
    fn few_indices(&self, n: u32) -> Option<core::ops::Range<u32>> {
        const FEW: usize = 8;
        let lost = n..self.sparse_length();
        (lost.len() <= FEW).then_some(lost)
    }

    /// The highest index from `n` on whose property cannot be deleted.
    pub fn last_fixed_index(&self, n: u32) -> Option<u32> {
        match self.few_indices(n) {
            Some(mut lost) => lost.rfind(|i| self.position(&alloc::format!("{i}")).is_some_and(|at| !self.props().attrs(at).configurable())),
            None => self.props().entries().into_iter().filter(|(_, p)| !p.configurable).filter_map(|(k, _)| crate::index_of_str(&k)).filter(|&i| i >= n).max(),
        }
    }

    pub fn set_array_length(&self, mc: &Mutation<'scope>, n: u32) {
        if !self.is_array() {
            return;
        }
        let len = n as usize;
        self.elements.truncate(mc, len);
        let dense = self.elements.len();
        // Growing leaves every element where it is: only what a shorter array loses is looked for
        if let Some(lost) = self.few_indices(n) {
            for i in lost.rev() {
                if let Some(at) = self.position(&alloc::format!("{i}")) {
                    self.props().remove(mc, at);
                }
            }
        } else {
            self.props().retain(mc, |k| crate::index_of_str(k).is_none_or(|i| i < n));
        }
        self.set_sparse_length(mc, if len > dense { n } else { 0 });
    }

    pub(crate) fn own_str(&self, mc: &Mutation<'scope>, k: &str) -> Option<Property<'scope>> {
        if self.is_array()
            && let Some(i) = crate::index_of_str(k)
            && let Some(v) = self.elements.get(i as usize)
        {
            return Some(Property::data(v));
        }
        self.get_own(mc, k)
    }

    pub(crate) fn own_slot(&self, mc: &Mutation<'scope>, key: Key<'_, 'scope>) -> Option<Property<'scope>> {
        match key {
            Key::Str(k) => self.own_str(mc, k),
            Key::Sym(_) if !self.has_symbols() => None,
            Key::Sym(s) => self.borrow().get_own_symbol(s),
        }
    }

    fn put_str(&self, mc: &Mutation<'scope>, k: &str, value: Value<'scope>) -> Option<bool> {
        match self.props().position(k) {
            Some(i) => match (self.props().attrs(i).writable(), self.props().slot(i)) {
                (true, Slot::Data(_)) => {
                    self.props().set_slot(mc, i, Slot::Data(value));
                    Some(true)
                }
                (false, Slot::Data(_)) => Some(false),
                _ => None,
            },
            None if self.non_extensible() => Some(false),
            None => {
                self.store_str(mc, k, Property::data(value));
                Some(true)
            }
        }
    }

    pub(crate) fn store_str(&self, mc: &Mutation<'scope>, k: &str, prop: Property<'scope>) {
        let plain = prop.enumerable && prop.writable && prop.configurable;
        let index = if self.is_array() { crate::index_of_str(k) } else { None };
        if let Some(i) = index {
            let (at, n) = (i as usize, self.elements.len());
            let stored = self.get_own(mc, k).is_some();
            match (prop.slot, plain) {
                (Slot::Data(v), true) if at < n => return self.elements.set(mc, at, v),
                (Slot::Data(v), true) if at == n && !stored => return self.elements.push(mc, v),
                _ if at < n => self.spill(mc, at),
                _ => {}
            }
        }
        self.define(mc, k, prop);
        if let Some(i) = index {
            self.raise_sparse_length(mc, i.saturating_add(1));
        }
    }

    pub(crate) fn unstore_str(&self, mc: &Mutation<'scope>, k: &str) {
        if self.is_array()
            && let Some(i) = crate::index_of_str(k)
            && (i as usize) < self.elements.len()
        {
            let (at, n) = (i as usize, self.elements.len());
            // Those behind it become properties. It does not: a property that goes makes a dictionary of them
            self.spill(mc, at + 1);
            self.elements.truncate(mc, at);
            self.raise_sparse_length(mc, u32::try_from(n).unwrap_or(u32::MAX));
        }
        if let Some(i) = self.position(k) {
            self.props().remove(mc, i);
        }
    }

    #[inline]
    fn resolved(&self, mc: &Mutation<'scope>, i: usize, mut p: Property<'scope>) -> Property<'scope> {
        if let Slot::Data(v) = p.slot
            && let Some(l) = v.as_lazy()
        {
            let v = l.resolve(self, mc);
            self.props().set_slot(mc, i, Slot::Data(v));
            p.slot = Slot::Data(v);
        }
        p
    }

    pub fn set_at(&self, mc: &Mutation<'scope>, at: usize, value: Value<'scope>) {
        if at < self.props().len() {
            self.props().set_slot(mc, at, Slot::Data(value));
        }
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        self.props().position(key)
    }

    fn push_prop(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        if key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            self.note_digit();
        }
        let proto = self.proto();
        self.props().push(mc, key, prop, || proto.map(|p| p.get().root_shape(mc)));
    }

    /// Defines properties it does not have, whose names differ.
    pub fn extend(&self, mc: &Mutation<'scope>, new: &[(crate::SmallStr, Property<'scope>)]) {
        debug_assert!(new.iter().all(|(k, _)| self.position(k).is_none()));
        if new.iter().any(|(k, _)| k.as_bytes().first().is_some_and(u8::is_ascii_digit)) {
            self.note_digit();
        }
        let proto = self.proto();
        self.props().extend(mc, new, || proto.map(|p| p.get().root_shape(mc)));
    }

    pub(crate) fn is_wide(&self) -> bool {
        self.class() & Class::WIDE != 0
    }

    /// The object keeps a shape however many properties it gets (up to `MAX_WIDE` when one is removed or redefined).
    pub fn widen(&self) {
        self.elements.marks.class.set(self.class() | Class::WIDE);
    }

    pub(crate) fn root_shape(&self, mc: &Mutation<'scope>) -> crate::ShapeRef<'scope> {
        let root = &self.rare_or_new(mc).shape_root;
        match root.get() {
            Some(h) => h,
            None => {
                let h = crate::Shape::empty(mc);
                root.set(Some(h));
                h
            }
        }
    }

    pub fn push_to(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slot: Slot<'scope>) {
        if to.digit_keys() {
            self.note_digit();
        }
        self.props().push_to(mc, to, slot);
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        if to.digit_keys() {
            self.note_digit();
        }
        self.props().fill(mc, to, slots);
    }

    pub fn share_regexp(mc: &Mutation<'scope>, data: RegExpData<'scope>) -> RegExpShared<'scope> {
        RegExpShared(mc.alloc(Fast::RegExp(data)))
    }

    pub fn regexp_with(mc: &Mutation<'scope>, proto: JsObject<'scope>, shared: RegExpShared<'scope>) -> JsObject<'scope> {
        let data = match ScopeLocal::get(shared.0) {
            Fast::RegExp(r) => *r,
            _ => unreachable!("a shared regexp body"),
        };
        let state = ObjectState { kind: ObjectKind::RegExp(data), ..ObjectState::default() };
        let class = Class::of(&state.kind) | Class::unit(&state).unwrap_or(0);
        let o = mc.alloc(Object { proto: GcSlot::from(Some(proto)), extra: GcSlot::from(Some(Fast::bare(shared.0))), props: crate::Cells::default(), elements: Object::marked(class) });
        o.mark(Self::FLAG_FAST);
        o
    }

    pub fn get_own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Property<'scope>> {
        self.props().lookup(key).map(|(i, p)| self.resolved(mc, i, p))
    }

    pub fn own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Value<'scope>> {
        self.get_own(mc, key).and_then(|p| p.value())
    }

    pub fn set(&self, mc: &Mutation<'scope>, key: &str, value: Value<'scope>) {
        match self.position(key) {
            Some(i) => {
                if self.props().attrs(i).writable() {
                    self.props().set_slot(mc, i, Slot::Data(value));
                }
            }
            None => self.push_prop(mc, key, Property::data(value)),
        }
    }

    pub fn define(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        match self.position(key) {
            Some(i) => self.props().replace(mc, i, prop),
            None => self.push_prop(mc, key, prop),
        }
    }

    /// The property of the private name `key`, or of a symbol that is none.
    pub fn private(&self, key: JsSymbol<'scope>) -> Option<Property<'scope>> {
        let key = ScopeLocal::get(key).private_key()?;
        self.props().lookup(key.text()).map(|(_, p)| p)
    }

    /// Gives the object, extensible or not, the property of the private name `key`.
    pub fn define_private(&self, mc: &Mutation<'scope>, key: JsSymbol<'scope>, prop: Property<'scope>) {
        if let Some(key) = ScopeLocal::get(key).private_key() {
            self.define(mc, key.text(), Property { enumerable: false, configurable: true, ..prop });
        }
    }

    pub fn remove_private(&self, mc: &Mutation<'scope>, key: JsSymbol<'scope>) {
        if let Some(key) = ScopeLocal::get(key).private_key() {
            self.remove(mc, key.text());
        }
    }

    pub fn remove(&self, mc: &Mutation<'scope>, key: &str) -> bool {
        match self.position(key) {
            Some(i) if self.props().attrs(i).configurable() => {
                self.props().remove(mc, i);
                true
            }
            Some(_) => false,
            None => true,
        }
    }
}

impl<'scope> From<ObjectKind<'scope>> for ObjectData<'scope> {
    fn from(kind: ObjectKind<'scope>) -> Self {
        Self { kind, ..Self::default() }
    }
}
