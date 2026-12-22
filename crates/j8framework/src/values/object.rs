//! Objects.

use super::buffer::{ArgumentsMap, BufferData, ElementKind, ViewData};
use super::collection::{Collection, Shift};
use super::coroutine::{Coroutine, Reaction, Settled};
use super::function::{Bound, Closure, Native, NativeClosure};
use super::host::HostData;
use super::iterator::{IterKind, IteratorHelper, IteratorState};
use super::primitive::{JsString, JsSymbol, RegExpData};
use super::property::{Property, Slot};
use crate::ValueKind;
use crate::{CellMut, CellRef, Collect, GcCell, GcSlot, Mutation, ScopeLocal};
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
    WrappedIterator(crate::IterRecord<'scope>),
    AccessorPair {
        get: Option<JsObject<'scope>>,
        set: Option<JsObject<'scope>>,
    },
    AsyncFromSyncIterator(crate::IterRecord<'scope>),
    ArrayBuffer(Box<BufferData>),
    Date(f64),
    Host(HostData<'scope>),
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
}

impl ObjectKind<'_> {
    pub(crate) fn has_ordinary_properties(&self) -> bool {
        !(matches!(self, ObjectKind::Proxy(_) | ObjectKind::Array | ObjectKind::TypedArray(..) | ObjectKind::ModuleNamespace(_) | ObjectKind::Arguments(_))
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
    pub privates: Few<(JsSymbol<'scope>, Property<'scope>)>,
    pub proto: Option<JsObject<'scope>>,
    pub sparse_length: u32,
    pub non_extensible: bool,
    pub length_readonly: bool,
}

impl<'scope> ObjectData<'scope> {
    pub fn ordinary(mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>, capacity: usize) -> JsObject<'scope> {
        mc.alloc_shareable(Object {
            proto: GcSlot::from(proto),
            call: GcSlot::default(),
            props: crate::Props::with_capacity(mc, capacity),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(Class::ORDINARY | Class::PLAIN | Class::UNIT_ORDINARY),
            non_extensible: crate::IsoCell::new(false),
            length_readonly: crate::IsoCell::new(false),
            flags: crate::IsoCell::new(0),
            sparse_length: crate::IsoCell::new(0),
            shape_root: crate::HandleSlot::default(),
            data: GcCell::empty(),
        })
    }

    pub fn alloc(self, mc: &Mutation<'scope>) -> JsObject<'scope> {
        let Self { kind, capacity, elements, symbols, privates, proto, sparse_length, non_extensible, length_readonly } = self;
        let state = ObjectState { kind, symbols, privates };
        let unit = Class::unit(&state);
        let class = Class::of(&state.kind) | unit.unwrap_or(0) | if state.symbols.is_empty() { 0 } else { Class::SYMBOLS };
        let call = Object::call_of(mc, &state.kind);
        let o = mc.alloc_shareable(Object {
            proto: GcSlot::from(proto),
            call: GcSlot::from(call),
            props: crate::Props::with_capacity(mc, capacity),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(class),
            non_extensible: crate::IsoCell::new(non_extensible),
            length_readonly: crate::IsoCell::new(length_readonly),
            flags: crate::IsoCell::new(0),
            sparse_length: crate::IsoCell::new(sparse_length),
            shape_root: crate::HandleSlot::default(),
            data: if unit.is_some() { GcCell::empty() } else { GcCell::new(mc, state) },
        });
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
    pub privates: Few<(JsSymbol<'scope>, Property<'scope>)>,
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
            ObjectKind::Ordinary | ObjectKind::Arguments(_) | ObjectKind::AccessorPair { .. } | ObjectKind::CollectionEra { .. } => "Object",
            ObjectKind::Error(_) => "Error",
            ObjectKind::Array => "Array",
            ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Bound(_) | ObjectKind::Resolver { .. } | ObjectKind::NativeClosure(_) => "Function",
            ObjectKind::Proxy(_) => "Proxy",
            ObjectKind::ArrayBuffer(_) => "ArrayBuffer",
            ObjectKind::Date(_) => "Date",
            ObjectKind::Host(_) => "Host",
            ObjectKind::ModuleNamespace(_) => "Module",
            ObjectKind::WeakRef(_) => "WeakRef",
            ObjectKind::FinalizationRegistry { .. } => "FinalizationRegistry",
            ObjectKind::RegExpStringIterator { .. } => "RegExp String Iterator",
            ObjectKind::TypedArray(..) => "TypedArray",
            ObjectKind::DataView(_) => "DataView",
            ObjectKind::Iterator(_) | ObjectKind::CollectionIterator { .. } | ObjectKind::IteratorHelper(_) | ObjectKind::WrappedIterator(_) | ObjectKind::AsyncFromSyncIterator(_) => "Iterator",
            ObjectKind::Coroutine(_) => "Generator",
            ObjectKind::Promise { .. } => "Promise",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Primitive(_) => "Primitive",
            ObjectKind::Map(_) => "Map",
            ObjectKind::Set(_) => "Set",
        };
        f.write_str(kind)
    }
}

#[derive(Clone, Copy, Collect)]
#[collect(no_drop)]
pub struct RegExpShared<'scope>(ScopeLocal<'scope, Fast<'scope>>);

#[derive(Collect)]
#[repr(C, u8)]
enum Fast<'scope> {
    Closure(Closure<'scope>),
    Native(Native),
    RegExp(RegExpData<'scope>),
}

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
        if !state.symbols.is_empty() || !state.privates.is_empty() {
            return None;
        }
        match &state.kind {
            ObjectKind::Ordinary => Some(Self::UNIT_ORDINARY),
            ObjectKind::Error(frames) if frames.is_empty() => Some(Self::UNIT_ERROR),
            ObjectKind::Array | ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::RegExp(_) => Some(Self::UNIT_DERIVED),
            _ => None,
        }
    }

    fn unit_state<'scope>(class: u8, fast: Option<&Fast<'scope>>) -> ObjectState<'scope> {
        let kind = match (class & Self::UNIT_MASK, fast) {
            (Self::UNIT_ERROR, _) => ObjectKind::Error(Vec::new()),
            (Self::UNIT_DERIVED, Some(Fast::Closure(c))) => ObjectKind::Function(*c),
            (Self::UNIT_DERIVED, Some(Fast::Native(n))) => ObjectKind::Native(*n),
            (Self::UNIT_DERIVED, Some(Fast::RegExp(r))) => ObjectKind::RegExp(*r),
            (Self::UNIT_DERIVED, None) => ObjectKind::Array,
            _ => ObjectKind::Ordinary,
        };
        ObjectState { kind, ..ObjectState::default() }
    }

    fn of(kind: &ObjectKind<'_>) -> u8 {
        let bit = |b: bool, v: u8| if b { v } else { 0 };
        bit(matches!(kind, ObjectKind::Array), Self::ARRAY)
            | bit(kind.has_ordinary_properties(), Self::ORDINARY)
            | bit(!matches!(kind, ObjectKind::Proxy(_) | ObjectKind::TypedArray(..) | ObjectKind::ModuleNamespace(_)), Self::PLAIN)
            | bit(kind.is_callable(), Self::CALLABLE)
    }
}

#[crate::heap]
#[repr(C)]
pub struct Object<'scope> {
    #[mutable(set = write_proto)]
    proto: Option<JsObject<'scope>>,
    call: GcSlot<'scope, Fast<'scope>>,
    props: crate::Props<'scope>,
    elements: crate::ValueArray<'scope>,
    shape_root: crate::HandleSlot<'scope, crate::Shape<'scope>>,
    data: GcCell<'scope, ObjectState<'scope>>,
    #[mutable]
    sparse_length: u32,
    class: crate::IsoCell<u8>,
    #[mutable]
    non_extensible: bool,
    #[mutable]
    length_readonly: bool,
    #[mutable]
    flags: u8,
}

// Everything on the heap leads back to an object, so this is where proving `Send` and `Sync` of any of it ends: left to the compiler, each proof walks
// the whole graph of types again, which took it minutes. The fields are checked below, as it would.
unsafe impl Send for Object<'_> {}

unsafe impl Sync for Object<'_> {}

const _: () = {
    const fn shared<'scope, T: Send + Sync>(_: for<'o> fn(&'o Object<'scope>) -> &'o T) {}
    shared(|o| &o.proto);
    shared(|o| &o.call);
    shared(|o| &o.props);
    shared(|o| &o.elements);
    shared(|o| &o.shape_root);
    shared(|o| &o.data);
    shared(|o| &o.sparse_length);
    shared(|o| &o.class);
    shared(|o| &o.non_extensible);
    shared(|o| &o.length_readonly);
    shared(|o| &o.flags);
};

#[cfg(all(target_os = "linux", feature = "crossheap"))]
impl Object<'_> {
    fn field_edges<T: paragc::Shared>(_: fn(&Self) -> &T, map: &mut paragc::EdgeMap, at: u32, offset: usize) {
        T::edges(map, at + paragc::EdgeMap::offset(offset));
    }
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
unsafe impl paragc::Shared for Object<'_> {
    fn edges(map: &mut paragc::EdgeMap, at: u32) {
        use core::mem::offset_of;
        Self::field_edges(|o| &o.proto, map, at, offset_of!(Object<'static>, proto));
        Self::field_edges(|o| &o.call, map, at, offset_of!(Object<'static>, call));
        Self::field_edges(|o| &o.props, map, at, offset_of!(Object<'static>, props));
        Self::field_edges(|o| &o.elements, map, at, offset_of!(Object<'static>, elements));
        Self::field_edges(|o| &o.shape_root, map, at, offset_of!(Object<'static>, shape_root));
        Self::field_edges(|o| &o.data, map, at, offset_of!(Object<'static>, data));
    }

    fn shareable(&self) -> bool {
        let class = self.class.get();
        let unit = class & Class::UNIT_MASK;
        let plain = class & (Class::PLAIN | Class::CALLABLE | Class::SYMBOLS) == Class::PLAIN;
        let kind = (class & Class::ARRAY == 0 && unit == Class::UNIT_ORDINARY) || (class & Class::ARRAY != 0 && unit == Class::UNIT_DERIVED);
        plain && kind && self.call.get().is_none() && !self.data.has_value() && !self.props.is_dict() && self.shape_root.get().is_none()
    }
}

const _: () = assert!(!core::mem::needs_drop::<Object<'static>>(), "objects need no destructor: sweeping skips them");

const _: () = assert!(core::mem::size_of::<Object<'static>>() == 200);

const _: () = assert!(core::mem::offset_of!(Object<'static>, proto) == 0);

const _: () = assert!(core::mem::offset_of!(Object<'static>, elements) == 136);

const _: () = assert!(core::mem::offset_of!(Object<'static>, sparse_length) == 192);

const _: () = assert!(core::mem::offset_of!(Object<'static>, class) == 196);

const _: () = assert!(core::mem::offset_of!(Object<'static>, non_extensible) == 197);

const _: () = assert!(core::mem::offset_of!(Object<'static>, length_readonly) == 198);

const _: () = assert!(core::mem::offset_of!(Object<'static>, flags) == 199);

const _: () = assert!(Class::ARRAY == 1, "compiled code tests the array bit as bit 32 of the word at the sparse length");

impl fmt::Debug for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.props.entries().into_iter().map(|(k, _)| k)).finish()?;
        fmt::Debug::fmt(&self.data, f)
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
        match self.data.get_or_init(|| self.obj.state_ref()) {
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
        self.data.get_or_init(|| {
            let (class, fast) = (self.obj.class(), self.obj.fast());
            self.obj.data.try_borrow_mut_or(self.mc, || Class::unit_state(class, fast)).expect("object state already borrowed")
        })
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
            self.obj.class.set(new);
            if (old ^ new) & !(Class::WIDE | Class::SYMBOLS) != 0 {
                self.obj.bump_if_watched();
            }
            let call = Object::call_of(self.mc, &d.kind);
            drop(d);
            if call.is_some() || self.obj.call.get().is_some() {
                self.obj.call.set(self.mc.gc_scope(), call);
            }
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
    pub(crate) const CALL_OFFSET: usize = core::mem::offset_of!(Object<'static>, call);
    pub(crate) const PROPS_OFFSET: usize = core::mem::offset_of!(Object<'static>, props);
    pub(crate) const CLASS_OFFSET: usize = core::mem::offset_of!(Object<'static>, class);
    pub(crate) const PLAIN_BIT: u8 = Class::PLAIN;
    pub(crate) const ARRAY_BIT: u8 = Class::ARRAY;
    pub const FAST_NATIVE_TAG: u8 = 1;
    pub const FAST_NATIVE_FN: usize = 8;

    pub fn borrow(&self) -> ObjRef<'_, 'scope> {
        ObjRef { obj: self, data: core::cell::OnceCell::new() }
    }

    pub fn try_borrow(&self) -> Option<ObjRef<'_, 'scope>> {
        let r = self.borrow();
        let d = if self.data.has_value() { StateRef::Cell(self.data.try_borrow()?) } else { StateRef::Unit(core::mem::ManuallyDrop::new(Class::unit_state(self.class(), self.fast()))) };
        let _ = r.data.set(d);
        Some(r)
    }

    fn state_ref(&self) -> StateRef<'_, 'scope> {
        if self.data.has_value() { StateRef::Cell(self.data.borrow()) } else { StateRef::Unit(core::mem::ManuallyDrop::new(Class::unit_state(self.class(), self.fast()))) }
    }

    pub fn borrow_mut<'a>(&'a self, mc: &'a Mutation<'scope>) -> ObjMut<'a, 'scope> {
        ObjMut { obj: self, mc, data: core::cell::OnceCell::new() }
    }

    fn call_of(mc: &Mutation<'scope>, kind: &ObjectKind<'scope>) -> Option<ScopeLocal<'scope, Fast<'scope>>> {
        match kind {
            ObjectKind::Function(c) => Some(mc.alloc(Fast::Closure(*c))),
            ObjectKind::Native(n) => Some(mc.alloc(Fast::Native(*n))),
            ObjectKind::RegExp(r) => Some(mc.alloc(Fast::RegExp(*r))),
            _ => None,
        }
    }

    fn fast(&self) -> Option<&'scope Fast<'scope>> {
        self.call.get().map(ScopeLocal::get)
    }

    #[inline]
    pub fn native(&self) -> Option<Native> {
        match self.fast()? {
            Fast::Native(n) => Some(*n),
            _ => None,
        }
    }

    #[inline]
    pub fn regexp(&self) -> Option<RegExpData<'scope>> {
        match self.fast()? {
            Fast::RegExp(r) => Some(*r),
            _ => None,
        }
    }

    #[inline]
    pub fn has_symbols(&self) -> bool {
        self.class() & Class::SYMBOLS != 0
    }

    #[inline]
    pub fn closure(&self) -> Option<Closure<'scope>> {
        match self.fast()? {
            Fast::Closure(c) => Some(*c),
            _ => None,
        }
    }

    pub fn set_proto(&self, mc: &Mutation<'scope>, proto: Option<JsObject<'scope>>) {
        self.write_proto(mc, proto);
        self.bump_if_watched();
    }

    #[inline]
    pub fn props(&self) -> &crate::Props<'scope> {
        &self.props
    }

    #[inline]
    pub fn elements(&self) -> &crate::ValueArray<'scope> {
        &self.elements
    }

    pub(crate) const FLAG_DIGIT: u8 = 1;
    pub(crate) const FLAG_WATCHED: u8 = 2;
    pub(crate) const SPARSE_OFFSET: usize = core::mem::offset_of!(Object<'static>, sparse_length);
    pub(crate) const ELEMENTS_OFFSET: usize = core::mem::offset_of!(Object<'static>, elements);

    pub(crate) fn digit_keys(&self) -> bool {
        self.flags() & Self::FLAG_DIGIT != 0
    }

    pub fn watched(&self) -> bool {
        self.flags() & Self::FLAG_WATCHED != 0
    }

    pub(crate) fn mark_watched(&self) {
        self.flags.set(self.flags() | Self::FLAG_WATCHED);
    }

    fn note_digit(&self) {
        if self.flags() & Self::FLAG_DIGIT == 0 {
            self.flags.set(self.flags() | Self::FLAG_DIGIT);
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
        self.class.get()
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
        self.data.has_value()
    }

    fn raise_sparse_length(&self, n: u32) {
        let old = self.sparse_length.get();
        if n > old {
            self.sparse_length.set(n);
            if old == 0 {
                self.bump_if_watched();
            }
        }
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
        self.raise_sparse_length(u32::try_from(n).unwrap_or(u32::MAX));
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
            Some(mut lost) => lost.rfind(|i| self.position(&alloc::format!("{i}")).is_some_and(|at| !self.props.attrs(at).configurable())),
            None => self.props.entries().into_iter().filter(|(_, p)| !p.configurable).filter_map(|(k, _)| crate::index_of_str(&k)).filter(|&i| i >= n).max(),
        }
    }

    pub fn set_array_length(&self, mc: &Mutation<'scope>, n: u32) {
        if !self.is_array() {
            return;
        }
        let len = n as usize;
        self.elements.truncate(mc, len);
        let dense = self.elements.len();
        let prev = self.sparse_length();
        // Growing leaves every element where it is: only what a shorter array loses is looked for
        if let Some(lost) = self.few_indices(n) {
            for i in lost.rev() {
                if let Some(at) = self.position(&alloc::format!("{i}")) {
                    self.props.remove(mc, at, self.is_wide());
                }
            }
        } else {
            self.props.retain(mc, |k| crate::index_of_str(k).is_none_or(|i| i < n));
        }
        let next = if len > dense { n } else { 0 };
        self.sparse_length.set(next);
        if (prev == 0) != (next == 0) {
            self.bump_if_watched();
        }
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
        match self.props.position(k) {
            Some(i) => match (self.props.attrs(i).writable(), self.props.slot(i)) {
                (true, Slot::Data(_)) => {
                    self.props.set_slot(mc, i, Slot::Data(value));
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
            self.raise_sparse_length(i.saturating_add(1));
        }
    }

    pub(crate) fn unstore_str(&self, mc: &Mutation<'scope>, k: &str) {
        if self.is_array()
            && let Some(i) = crate::index_of_str(k)
            && (i as usize) < self.elements.len()
        {
            self.spill(mc, i as usize);
        }
        if let Some(i) = self.position(k) {
            self.props.remove(mc, i, self.is_wide());
        }
    }

    #[inline]
    fn resolved(&self, mc: &Mutation<'scope>, i: usize, mut p: Property<'scope>) -> Property<'scope> {
        if let Slot::Data(v) = p.slot
            && let Some(l) = v.as_lazy()
        {
            let v = l.resolve(self, mc);
            self.props.set_slot(mc, i, Slot::Data(v));
            p.slot = Slot::Data(v);
        }
        p
    }

    pub fn set_at(&self, mc: &Mutation<'scope>, at: usize, value: Value<'scope>) {
        if at < self.props.len() {
            self.props.set_slot(mc, at, Slot::Data(value));
        }
    }

    pub fn position(&self, key: &str) -> Option<usize> {
        self.props.position(key)
    }

    fn push_prop(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        if key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            self.note_digit();
        }
        let proto = self.proto();
        self.props.push(mc, key, prop, self.is_wide(), || proto.map(|p| p.get().root_shape(mc)));
    }

    fn is_wide(&self) -> bool {
        self.class() & Class::WIDE != 0
    }

    /// The object keeps a shape however many properties it gets (up to `MAX_WIDE` when one is removed or redefined).
    pub fn widen(&self) {
        self.class.set(self.class.get() | Class::WIDE);
    }

    pub(crate) fn root_shape(&self, mc: &Mutation<'scope>) -> crate::ShapeRef<'scope> {
        match self.shape_root.get() {
            Some(h) => h,
            None => {
                let h = crate::Shape::empty(mc);
                self.shape_root.set(Some(h));
                h
            }
        }
    }

    pub fn push_to(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slot: Slot<'scope>) {
        if to.digit_keys() {
            self.note_digit();
        }
        self.props.push_to(mc, to, slot);
    }

    pub fn fill(&self, mc: &Mutation<'scope>, to: crate::ShapeRef<'scope>, slots: impl IntoIterator<Item = Slot<'scope>>) {
        if to.digit_keys() {
            self.note_digit();
        }
        self.props.fill(mc, to, slots);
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
        mc.alloc_shareable(Object {
            proto: GcSlot::from(Some(proto)),
            call: GcSlot::from(Some(shared.0)),
            props: crate::Props::default(),
            elements: crate::ValueArray::default(),
            class: crate::IsoCell::new(class),
            non_extensible: crate::IsoCell::new(false),
            length_readonly: crate::IsoCell::new(false),
            flags: crate::IsoCell::new(0),
            sparse_length: crate::IsoCell::new(0),
            shape_root: paragc::HandleSlot::default(),
            data: GcCell::empty(),
        })
    }

    pub fn get_own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Property<'scope>> {
        self.props.lookup(key).map(|(i, p)| self.resolved(mc, i, p))
    }

    pub fn own(&self, mc: &Mutation<'scope>, key: &str) -> Option<Value<'scope>> {
        self.get_own(mc, key).and_then(|p| p.value())
    }

    pub fn set(&self, mc: &Mutation<'scope>, key: &str, value: Value<'scope>) {
        match self.position(key) {
            Some(i) => {
                if self.props.attrs(i).writable() {
                    self.props.set_slot(mc, i, Slot::Data(value));
                }
            }
            None => self.push_prop(mc, key, Property::data(value)),
        }
    }

    pub fn define(&self, mc: &Mutation<'scope>, key: &str, prop: Property<'scope>) {
        match self.position(key) {
            Some(i) => self.props.replace(mc, i, prop, self.is_wide()),
            None => self.push_prop(mc, key, prop),
        }
    }

    pub fn remove(&self, mc: &Mutation<'scope>, key: &str) -> bool {
        match self.position(key) {
            Some(i) if self.props.attrs(i).configurable() => {
                self.props.remove(mc, i, self.is_wide());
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
