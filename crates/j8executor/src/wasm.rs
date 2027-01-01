use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

mod atomic;
mod entity;
mod gc;
mod jit;
mod js;
mod simd;
mod types;

pub use entity::{
    CellsBrand, FuncBrand, GlobalBrand, InstanceBrand, MemoryBrand, TableBrand, TagBrand, TypesBrand, WasmCells, WasmCompiled, WasmFunc, WasmGlobal, WasmInstance, WasmMemory, WasmTable, WasmTag,
    WasmTypes,
};
use entity::{Code, Held, Ptr};
use gc::{Objects, WasmObject, Word};
use j8bytecode::{
    Decoded, OperandValue, WasmBytecode, WasmCatchKind, WasmCompositeType, WasmExport, WasmExternKind, WasmFuncType, WasmGlobalType, WasmImportKind, WasmMemoryType, WasmModule, WasmSegmentMode,
    WasmStorageType, WasmTableType, WasmValType,
};
use j8framework::{GcSlot, IsoCell, Limits, Mutation, ScopeLocal, Static, WordSlot};
use j8lockfree::AtomicRefCell;
use jit::WasmJit;
pub use jit::{WasmCtx, WasmJitFunction, WasmMachine, WasmTier};
pub use js::{WasmModuleHandle, WebAssembly};
use types::{Hierarchy, Layout, Types};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmTrap {
    Unreachable,
    IntegerDivideByZero,
    IntegerOverflow,
    InvalidConversion,
    OutOfBoundsMemory,
    UnalignedAtomic,
    /// a wait on memory that no other agent could wake
    UnsharedWait,
    OutOfBoundsTable,
    UndefinedElement,
    UninitializedElement,
    IndirectCallTypeMismatch,
    NullReference,
    CallStackExhausted,
    NullStructure,
    NullArray,
    NullI31,
    CastFailure,
    OutOfBoundsArray,
    /// no room for an object
    OutOfMemory,
    Exception,
    Unsupported,
}

impl WasmTrap {
    pub const fn message(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::IntegerDivideByZero => "integer divide by zero",
            Self::IntegerOverflow => "integer overflow",
            Self::InvalidConversion => "invalid conversion to integer",
            Self::OutOfBoundsMemory => "out of bounds memory access",
            Self::UnalignedAtomic => "unaligned atomic",
            Self::UnsharedWait => "expected shared memory",
            Self::OutOfBoundsTable => "out of bounds table access",
            Self::UndefinedElement => "undefined element",
            Self::UninitializedElement => "uninitialized element",
            Self::IndirectCallTypeMismatch => "indirect call type mismatch",
            Self::NullReference => "null reference",
            Self::CallStackExhausted => "call stack exhausted",
            Self::NullStructure => "null structure reference",
            Self::NullArray => "null array reference",
            Self::NullI31 => "null i31 reference",
            Self::CastFailure => "cast failure",
            Self::OutOfBoundsArray => "out of bounds array access",
            Self::OutOfMemory => "no memory for an object",
            Self::Exception => "uncaught exception",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmThrow {
    Trap(WasmTrap),
    Exception(u64),
}

impl From<WasmTrap> for WasmThrow {
    fn from(t: WasmTrap) -> Self {
        Self::Trap(t)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmRef {
    Null,
    Func,
    Host(u32),
    I31(i32),
    Struct,
    Array,
    Exn,
    Js(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128(u128),
    Ref(WasmRef),
}

impl WasmValue {
    pub fn vector(self) -> u128 {
        if let Self::V128(v) = self { v } else { 0 }
    }

    pub fn slot(self) -> u64 {
        match self {
            Self::I32(v) => u64::from(v.cast_unsigned()),
            Self::I64(v) => v.cast_unsigned(),
            Self::F32(v) => u64::from(v),
            Self::F64(v) => v,
            Self::V128(v) => u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0),
            Self::Ref(r) => u64::from(match r {
                WasmRef::Host(n) => Word::Host(n),
                WasmRef::I31(v) => Word::I31(v),
                WasmRef::Js(w) => Word::Js(w),
                _ => Word::Null,
            }),
        }
    }

    pub fn words(self) -> (u64, u128) {
        (self.slot(), self.vector())
    }
}

#[derive(Clone, Copy)]
struct Slot(u64);

impl Slot {
    fn u32(self) -> u32 {
        u32::try_from(self.0 & u64::from(u32::MAX)).unwrap_or(0)
    }

    fn i32(self) -> i32 {
        self.u32().cast_signed()
    }

    fn f32(self) -> f32 {
        f32::from_bits(self.u32())
    }

    fn f64(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Clone, Copy)]
pub enum WasmExtern<'scope> {
    Func(ScopeLocal<'scope, WasmFunc<'scope>>),
    Table(ScopeLocal<'scope, WasmTable<'scope>>),
    Memory(ScopeLocal<'scope, WasmMemory<'scope>>),
    Global(ScopeLocal<'scope, WasmGlobal<'scope>>),
    Tag(ScopeLocal<'scope, WasmTag<'scope>>),
}

impl From<WasmExtern<'_>> for WasmExternKind {
    fn from(e: WasmExtern<'_>) -> Self {
        match e {
            WasmExtern::Func(_) => Self::Func,
            WasmExtern::Table(_) => Self::Table,
            WasmExtern::Memory(_) => Self::Memory,
            WasmExtern::Global(_) => Self::Global,
            WasmExtern::Tag(_) => Self::Tag,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmLinkError {
    IncompatibleImport,
    MissingImport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmInstantiateError {
    Link(WasmLinkError),
    Trap(WasmThrow),
}

impl From<WasmThrow> for WasmInstantiateError {
    fn from(t: WasmThrow) -> Self {
        Self::Trap(t)
    }
}

impl From<WasmTrap> for WasmInstantiateError {
    fn from(t: WasmTrap) -> Self {
        Self::Trap(WasmThrow::Trap(t))
    }
}

/// What a function gave, each as the word and the vector of a register.
pub type WasmResults = Result<Vec<(u64, u128)>, WasmThrow>;

pub trait WasmHost<'scope> {
    /// As [`WasmHost::call`] with what the store goes on with after it, to give back: a host that has the collector look through it, and write back what
    /// moved, may let its heap be collected meanwhile. `func` and `mc` are all it may use of the store's then, and `func` only before.
    fn call_kept(
        &mut self,
        mc: &Mutation<'scope>,
        func: &'scope WasmFunc<'scope>,
        ty: &WasmFuncType,
        args: &[(u64, u128)],
        running: alloc::boxed::Box<WasmRunning<'scope>>,
    ) -> (WasmResults, alloc::boxed::Box<WasmRunning<'scope>>) {
        (self.call(mc, func, ty, args), running)
    }

    fn call(&mut self, mc: &Mutation<'scope>, func: &'scope WasmFunc<'scope>, ty: &WasmFuncType, args: &[(u64, u128)]) -> WasmResults;
}

/// The calls into WebAssembly that wait for one of the host's.
#[derive(Default)]
pub struct WasmRunning<'scope> {
    types: Option<&'scope WasmTypes>,
    frames: Vec<Activation<'scope>>,
    stack: Vec<u64>,
}

impl<'scope> j8framework::Kept<'scope> for WasmRunning<'scope> {
    fn each(&mut self, f: &mut dyn FnMut(&mut j8framework::Value<'scope>)) {
        fn object<'scope, T>(at: &mut &'scope T, f: &mut dyn FnMut(&mut j8framework::Value<'scope>)) {
            let word = word(Ptr::at(*at), f);
            if let Some(there) = Ptr::get(word) {
                *at = there;
            }
        }
        fn word<'scope>(word: u64, f: &mut dyn FnMut(&mut j8framework::Value<'scope>)) -> u64 {
            // SAFETY: references are encoded as values are, and only the collector sees this one.
            let mut v = unsafe { j8framework::Value::from_bits(word) };
            f(&mut v);
            v.bits()
        }
        if let Some(types) = &mut self.types {
            object(types, f);
        }
        for frame in &mut self.frames {
            object(&mut frame.instance, f);
            let offset = frame.pc.checked_sub(1).and_then(|at| frame.code.ops.get(at)).map_or(u32::MAX, |d| u32::try_from(d.offset).unwrap_or(u32::MAX));
            for register in frame.code.references.during(offset) {
                let held = &mut self.stack[frame.fp + register as usize];
                *held = word(*held, f);
            }
        }
    }
}

struct Activation<'scope> {
    instance: &'scope WasmInstance<'scope>,
    code: Arc<Code>,
    fp: usize,
    pc: usize,
}

const MAX_DEPTH: usize = 50_000;
const POLL_TICKS: u32 = 1024;
/// How many values of a call are passed without memory of their own.
const FEW: usize = 8;
/// How many types of the host's functions a store remembers.
const SIGNATURES: usize = 16;
const MAX_TABLE: u64 = 10_000_000;
const FLAG_TO_NULLABLE: OperandValue = 0b10;

impl WasmTypes {
    pub fn alloc<'scope>(mc: &Mutation<'scope>) -> ScopeLocal<'scope, Self> {
        mc.alloc(Self(Static(AtomicRefCell::new(Types::default()))))
    }
}

pub struct WasmStore<'a, 'scope> {
    mc: &'a Mutation<'scope>,
    types: &'scope WasmTypes,
    host: &'a mut dyn WasmHost<'scope>,
    stack: Vec<u64>,
    vstack: Vec<u128>,
    thrown: u64,
    oom: bool,
    limits: Option<Limits<'a>>,
    ticks: u32,
    tier: Option<&'a dyn WasmTier>,
    ctx: alloc::boxed::Box<WasmCtx>,
    /// Given to the host with what [`WasmHost::call_kept`] says, if the caller of the store goes on with nothing of the heap.
    running: Option<alloc::boxed::Box<WasmRunning<'scope>>>,
    signatures: Vec<(u32, Arc<WasmFuncType>)>,
}

impl<'a, 'scope> WasmStore<'a, 'scope> {
    pub fn new(mc: &'a Mutation<'scope>, types: ScopeLocal<'scope, WasmTypes>, host: &'a mut dyn WasmHost<'scope>) -> Self {
        Self {
            mc,
            types: types.get(),
            host,
            stack: Vec::new(),
            vstack: Vec::new(),
            thrown: 0,
            oom: false,
            limits: None,
            ticks: POLL_TICKS,
            tier: None,
            ctx: alloc::boxed::Box::default(),
            running: None,
            signatures: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_limits(mut self, limits: Limits<'a>) -> Self {
        self.limits = Some(limits);
        self
    }

    /// For a caller that uses nothing of the heap after [`WasmStore::invoke`] but what that returns and what it told the collector of: see
    /// [`WasmHost::call_kept`]. Compiled code has its references where nobody finds them, so a store with a tier does not say that.
    #[must_use]
    pub fn collectable(mut self) -> Self {
        self.running = self.tier.is_none().then(alloc::boxed::Box::default);
        self
    }

    #[inline]
    fn tick(&mut self) -> Result<(), WasmTrap> {
        self.ticks -= 1;
        if self.ticks == 0 { self.poll() } else { Ok(()) }
    }

    #[cold]
    fn poll(&mut self) -> Result<(), WasmTrap> {
        self.ticks = POLL_TICKS;
        match self.limits {
            Some(l) if l.poll(self.mc) => Err(WasmTrap::Unsupported),
            _ => Ok(()),
        }
    }

    fn registry(&self) -> j8lockfree::AtomicRef<'_, Types> {
        self.types.0.borrow()
    }

    pub fn func_type_id(&self, ty: &WasmFuncType) -> u32 {
        self.types.0.borrow_mut().func(ty)
    }

    pub fn func_type(&self, f: &WasmFunc<'_>) -> WasmFuncType {
        self.registry().get(f.canon).sub.func().cloned().unwrap_or_default()
    }

    pub fn host_func(&self, ty: &WasmFuncType, host: u64) -> ScopeLocal<'scope, WasmFunc<'scope>> {
        let canon = self.func_type_id(ty);
        self.mc.alloc(WasmFunc { canon, index: 0, instance: GcSlot::default(), host: WordSlot::new(host), js: WordSlot::new(0) })
    }

    pub fn host_table(&self, ty: WasmTableType, init: u64) -> ScopeLocal<'scope, WasmTable<'scope>> {
        let n = usize::try_from(ty.limits.min).unwrap_or(0);
        let cells = WasmCells::alloc(self.mc, core::iter::repeat_n(init, n));
        self.mc.alloc(WasmTable::new(ty, cells))
    }

    /// As [`WasmStore::host_table`]; None when there is no room for it.
    pub fn try_host_table(&self, ty: WasmTableType, init: u64) -> Option<ScopeLocal<'scope, WasmTable<'scope>>> {
        let n = usize::try_from(ty.limits.min).ok()?;
        let cells = WasmCells::try_alloc(self.mc, self.limits.as_ref(), n, core::iter::repeat_n(init, n))?;
        Some(self.mc.alloc(WasmTable::new(ty, cells)))
    }

    pub fn host_memory(&self, ty: WasmMemoryType) -> ScopeLocal<'scope, WasmMemory<'scope>> {
        self.mc.alloc(WasmMemory::new(ty))
    }

    pub fn try_host_memory(&self, ty: WasmMemoryType) -> Option<ScopeLocal<'scope, WasmMemory<'scope>>> {
        let memory = match &self.limits {
            Some(limits) => WasmMemory::try_new_within(ty, self.mc, limits),
            None => WasmMemory::try_new(ty),
        };
        memory.map(|m| self.mc.alloc(m))
    }

    pub fn out_of_memory(&self) -> bool {
        self.oom
    }

    pub fn host_global(&self, ty: WasmGlobalType, v: (u64, u128)) -> ScopeLocal<'scope, WasmGlobal<'scope>> {
        self.mc.alloc(WasmGlobal::new(ty, v))
    }

    pub fn host_tag(&self, ty: &WasmFuncType) -> ScopeLocal<'scope, WasmTag<'scope>> {
        let canon = self.func_type_id(ty);
        self.mc.alloc(WasmTag { canon, js: WordSlot::new(0) })
    }

    /// As [`WasmStore::host_tag`]; None when there is no room for its type.
    pub fn try_host_tag(&self, ty: &WasmFuncType) -> Option<ScopeLocal<'scope, WasmTag<'scope>>> {
        let canon = match &self.limits {
            Some(limits) => self.types.0.borrow_mut().func_within(ty, self.mc, limits)?,
            None => self.func_type_id(ty),
        };
        Some(self.mc.alloc(WasmTag { canon, js: WordSlot::new(0) }))
    }

    pub fn export(instance: &WasmInstance<'scope>, name: &str) -> Option<WasmExtern<'scope>> {
        Self::exported(instance, instance.module.module.export(name)?)
    }

    /// What `e`, one of the exports of `instance`'s module, is in `instance`.
    pub fn exported(instance: &WasmInstance<'scope>, e: &WasmExport) -> Option<WasmExtern<'scope>> {
        let i = e.index as usize;
        Some(match e.kind {
            WasmExternKind::Func => WasmExtern::Func(instance.funcs[i].get()?),
            WasmExternKind::Table => WasmExtern::Table(instance.tables[i].get()?),
            WasmExternKind::Memory => WasmExtern::Memory(instance.memories[i].get()?),
            WasmExternKind::Global => WasmExtern::Global(instance.globals[i].get()?),
            WasmExternKind::Tag => WasmExtern::Tag(instance.tags[i].get()?),
        })
    }

    pub fn value(&self, ty: WasmValType, (s, v): (u64, u128)) -> WasmValue {
        match ty {
            WasmValType::I32 => WasmValue::I32(Slot(s).i32()),
            WasmValType::I64 => WasmValue::I64(s.cast_signed()),
            WasmValType::F32 => WasmValue::F32(Slot(s).u32()),
            WasmValType::F64 => WasmValue::F64(s),
            WasmValType::V128 => WasmValue::V128(v),
            WasmValType::Ref(t) => {
                let h = self.registry().hierarchy(t.heap);
                WasmValue::Ref(match Word::decode(s, h) {
                    Word::Null => WasmRef::Null,
                    Word::Func(_) => WasmRef::Func,
                    Word::Host(n) => WasmRef::Host(n),
                    Word::I31(v) => WasmRef::I31(v),
                    Word::Js(w) => WasmRef::Js(w),
                    Word::Object(_) if h == Hierarchy::Exn => WasmRef::Exn,
                    Word::Object(w) => match self.composite(w) {
                        Some(true) => WasmRef::Array,
                        _ => WasmRef::Struct,
                    },
                })
            }
        }
    }

    fn composite(&self, w: u64) -> Option<bool> {
        let o = WasmObject::get(w).filter(|o| !o.is_box())?;
        Some(matches!(self.registry().get(o.head()).sub.composite, WasmCompositeType::Array(_)))
    }

    pub fn hierarchy(&self, h: j8bytecode::WasmHeapType) -> Hierarchy {
        self.registry().hierarchy(h)
    }

    fn limits_match(have: (u64, Option<u64>), want: (u64, Option<u64>)) -> bool {
        have.0 >= want.0
            && match (have.1, want.1) {
                (_, None) => true,
                (Some(h), Some(w)) => h <= w,
                (None, Some(_)) => false,
            }
    }

    fn link(&self, kind: &WasmImportKind, ext: WasmExtern<'scope>, ids: &[u32]) -> Result<(), WasmLinkError> {
        let canon = |i: u32| ids[i as usize];
        let types = self.registry();
        let ok = match (kind, ext) {
            (WasmImportKind::Func(t), WasmExtern::Func(f)) => types.sub(f.get().canon, canon(*t)),
            (WasmImportKind::Table(t), WasmExtern::Table(x)) => {
                let have = x.get();
                let size = u64::try_from(have.cells().len()).unwrap_or(0);
                WasmValType::Ref(have.ty.element) == WasmValType::Ref(t.element).map(&canon)
                    && have.ty.table64 == t.table64
                    && Self::limits_match((size, have.ty.limits.max), (t.limits.min, t.limits.max))
            }
            (WasmImportKind::Memory(t), WasmExtern::Memory(x)) => {
                let have = x.get();
                have.ty.memory64 == t.memory64 && have.ty.page_size_log2 == t.page_size_log2 && Self::limits_match((have.pages(), have.ty.limits.max), (t.limits.min, t.limits.max))
            }
            (WasmImportKind::Global(t), WasmExtern::Global(g)) => {
                let have = *g.get().ty;
                let want = t.content.map(&canon);
                have.mutable == t.mutable && if t.mutable { have.content == want } else { types.val_sub(have.content, want) }
            }
            (WasmImportKind::Tag(t), WasmExtern::Tag(x)) => x.get().canon == canon(*t),
            _ => false,
        };
        if ok { Ok(()) } else { Err(WasmLinkError::IncompatibleImport) }
    }

    fn define_memories(&mut self, types: &[WasmMemoryType], slots: &mut [GcSlot<'scope, WasmMemory<'scope>>]) -> Result<(), WasmInstantiateError> {
        self.oom = false;
        for (slot, &ty) in slots.iter_mut().zip(types) {
            let memory = self.try_host_memory(ty).ok_or_else(|| self.no_room())?;
            *slot = GcSlot::from(memory);
        }
        Ok(())
    }

    fn define_tables(&mut self, module: &WasmModule, instance: &'scope WasmInstance<'scope>, imported: usize) -> Result<(), WasmInstantiateError> {
        let canon = |i: u32| instance.ty(i as usize);
        for (i, t) in module.tables.iter().enumerate() {
            let init = match t.init {
                Some(x) => self.eval(instance, x)?.0,
                None => 0,
            };
            let element = match WasmValType::Ref(t.ty.element).map(&canon) {
                WasmValType::Ref(r) => r,
                _ => t.ty.element,
            };
            let table = self.try_host_table(WasmTableType { element, ..t.ty }, init).ok_or_else(|| self.no_room())?;
            instance.tables[imported + i].set(self.mc.gc_scope(), Some(table));
        }
        Ok(())
    }

    fn define_elements(&mut self, module: &WasmModule, instance: &'scope WasmInstance<'scope>) -> Result<(), WasmInstantiateError> {
        for (i, el) in module.elements.iter().enumerate() {
            let mut items = Vec::with_capacity(el.items.len());
            for &x in &el.items {
                items.push(self.eval(instance, x)?.0);
            }
            let cells = WasmCells::try_alloc(self.mc, self.limits.as_ref(), items.len(), items).ok_or_else(|| self.no_room())?;
            instance.elems[i].set(self.mc.gc_scope(), Some(cells));
        }
        Ok(())
    }

    fn no_room(&mut self) -> WasmInstantiateError {
        self.oom = true;
        WasmInstantiateError::Trap(WasmThrow::Trap(WasmTrap::OutOfMemory))
    }

    pub fn instantiate(&mut self, compiled: &Arc<WasmCompiled>, imports: &[WasmExtern<'scope>]) -> Result<ScopeLocal<'scope, WasmInstance<'scope>>, WasmInstantiateError> {
        let module = &compiled.module;
        if imports.len() != module.imports.len() {
            return Err(WasmInstantiateError::Link(WasmLinkError::MissingImport));
        }
        let ids = match &self.limits {
            Some(limits) => self.types.0.borrow_mut().canonicalize_within(module, self.mc, limits),
            None => Some(self.types.0.borrow_mut().canonicalize(module)),
        };
        let ids = ids.ok_or_else(|| self.no_room())?;
        for (imp, &ext) in module.imports.iter().zip(imports) {
            self.link(&imp.kind, ext, &ids).map_err(WasmInstantiateError::Link)?;
        }
        let canon = |i: u32| ids[i as usize];
        let count = |k: WasmExternKind, defined: usize| module.imported(k).count() + defined;
        let (mut funcs, mut tables, mut memories, mut globals, mut tags) = (
            Self::slots(module.functions.len()),
            Self::slots(count(WasmExternKind::Table, module.tables.len())),
            Self::slots(count(WasmExternKind::Memory, module.memories.len())),
            Self::slots(count(WasmExternKind::Global, module.globals.len())),
            Self::slots(count(WasmExternKind::Tag, module.tags.len())),
        );
        let mut at = [0usize; 5];
        for &ext in imports {
            match ext {
                WasmExtern::Func(f) => (funcs[at[0]], at[0]) = (GcSlot::from(f), at[0] + 1),
                WasmExtern::Table(t) => (tables[at[1]], at[1]) = (GcSlot::from(t), at[1] + 1),
                WasmExtern::Memory(m) => (memories[at[2]], at[2]) = (GcSlot::from(m), at[2] + 1),
                WasmExtern::Global(g) => (globals[at[3]], at[3]) = (GcSlot::from(g), at[3] + 1),
                WasmExtern::Tag(t) => (tags[at[4]], at[4]) = (GcSlot::from(t), at[4] + 1),
            }
        }
        self.define_memories(&module.memories, &mut memories[at[2]..])?;
        for (i, &t) in module.tags.iter().enumerate() {
            tags[at[4] + i] = GcSlot::from(self.mc.alloc(WasmTag { canon: canon(t), js: WordSlot::new(0) }));
        }
        let mc = self.mc;
        let slots = funcs.len() + tables.len() + memories.len() + globals.len() + tags.len() + module.elements.len();
        let lists = slots * size_of::<GcSlot<'scope, WasmFunc<'scope>>>() + size_of_val(&*ids) + module.data.len() * size_of::<IsoCell<bool>>();
        let held = Held::of(mc, self.limits.as_ref(), lists).ok_or_else(|| self.no_room())?;
        let inst = mc.alloc(WasmInstance {
            module: Static(compiled.clone()),
            types: Static(ids.clone().into()),
            funcs: funcs.into(),
            tables: tables.into(),
            memories: memories.into(),
            globals: globals.into(),
            tags: tags.into(),
            elems: Self::slots(module.elements.len()).into(),
            data: module.data.iter().map(|_| IsoCell::new(false)).collect(),
            js: WordSlot::new(0),
            held: Static(held.0),
        });
        let instance = inst.get();
        for (i, f) in module.functions.iter().enumerate().skip(at[0]) {
            let func = mc.alloc(WasmFunc { canon: canon(f.ty), index: u32::try_from(i).unwrap_or(0), instance: GcSlot::from(inst), host: WordSlot::new(0), js: WordSlot::new(0) });
            instance.funcs[i].set(mc.gc_scope(), Some(func));
        }
        for (i, g) in module.globals.iter().enumerate() {
            let v = self.eval(instance, g.init)?;
            let ty = WasmGlobalType { content: g.ty.content.map(&canon), mutable: g.ty.mutable };
            instance.globals[at[3] + i].set(mc.gc_scope(), Some(self.host_global(ty, v)));
        }
        self.define_tables(module, instance, at[1])?;
        self.define_elements(module, instance)?;
        for (i, el) in module.elements.iter().enumerate() {
            match el.mode {
                WasmSegmentMode::Active { index, offset } => {
                    let at = self.eval(instance, offset)?.0;
                    let n = u64::try_from(el.items.len()).unwrap_or(0);
                    Self::table_init(mc, instance, index, u32::try_from(i).unwrap_or(0), at, 0, n)?;
                    instance.elems[i].set(mc.gc_scope(), None);
                }
                WasmSegmentMode::Declared => instance.elems[i].set(mc.gc_scope(), None),
                WasmSegmentMode::Passive => {}
            }
        }
        for (i, d) in module.data.iter().enumerate() {
            if let WasmSegmentMode::Active { index, offset } = d.mode {
                let at = self.eval(instance, offset)?.0;
                let n = u64::try_from(d.bytes.len()).unwrap_or(0);
                Self::memory_init(instance, index, u32::try_from(i).unwrap_or(0), at, 0, n)?;
                instance.data[i].set(true);
            }
        }
        if let Some(s) = module.start {
            let f = instance.funcs[s as usize].get().ok_or(WasmTrap::Unsupported)?;
            self.invoke(f, &[])?;
        }
        Ok(inst)
    }

    fn slots<T>(n: usize) -> Vec<GcSlot<'scope, T>> {
        (0..n).map(|_| GcSlot::default()).collect()
    }

    fn eval(&mut self, instance: &'scope WasmInstance<'scope>, init: u32) -> Result<(u64, u128), WasmThrow> {
        let fp = self.stack.len();
        let code = instance.module.init(init);
        let frame = self.frame(instance, code, fp);
        self.call(frame)?;
        let v = (self.stack[fp], self.vstack[fp]);
        self.truncate(fp);
        Ok(v)
    }

    fn truncate(&mut self, n: usize) {
        self.stack.truncate(n);
        self.vstack.truncate(n);
    }

    fn reserve(&mut self, n: usize) {
        if self.stack.len() < n {
            self.stack.resize(n, 0);
            self.vstack.resize(n, 0);
        }
    }

    fn copy(&mut self, from: usize, to: usize, n: usize) {
        self.stack.copy_within(from..from + n, to);
        self.vstack.copy_within(from..from + n, to);
    }

    pub fn invoke(&mut self, func: ScopeLocal<'scope, WasmFunc<'scope>>, args: &[(u64, u128)]) -> WasmResults {
        let n = self.func_type(func.get()).results.len();
        let fp = self.stack.len();
        self.stack.extend(args.iter().map(|a| a.0));
        self.vstack.extend(args.iter().map(|a| a.1));
        self.reserve(fp + n);
        let r = self.enter(func.get(), fp);
        let out = r.map(|()| (0..n).map(|i| (self.stack[fp + i], self.vstack[fp + i])).collect());
        self.truncate(fp);
        let thrown = core::mem::take(&mut self.thrown);
        out.map_err(|t| if t == WasmTrap::Exception { WasmThrow::Exception(thrown) } else { WasmThrow::Trap(t) })
    }

    fn enter(&mut self, func: &'scope WasmFunc<'scope>, fp: usize) -> Result<(), WasmTrap> {
        match func.instance.get() {
            Some(inst) => {
                let instance = inst.get();
                let code = instance.module.code(func.index);
                if let Some(m) = WasmJit::jitted(self, &code) {
                    return WasmJit::machine(self, m.call, instance, &code, fp);
                }
                let frame = self.frame(instance, code, fp);
                self.call(frame)
            }
            None => self.host(func, fp, &mut Vec::new()),
        }
    }

    fn host(&mut self, func: &'scope WasmFunc<'scope>, fp: usize, frames: &mut Vec<Activation<'scope>>) -> Result<(), WasmTrap> {
        let ty = self.signature(func);
        let n = ty.params.len();
        let arg = |i: usize| (self.stack.get(fp + i).copied().unwrap_or(0), self.vstack.get(fp + i).copied().unwrap_or(0));
        let few: [_; FEW] = core::array::from_fn(|i| if i < n { arg(i) } else { (0, 0) });
        let many: Vec<_> = if n > FEW { (0..n).map(arg).collect() } else { Vec::new() };
        let args = few.get(..n).unwrap_or(&many);
        let results = match self.call_host(func, &ty, args, frames) {
            Ok(r) => r,
            Err(WasmThrow::Trap(t)) => return Err(t),
            Err(WasmThrow::Exception(w)) => {
                self.thrown = w;
                return Err(WasmTrap::Exception);
            }
        };
        self.reserve(fp + results.len());
        for (i, (s, v)) in results.into_iter().enumerate() {
            self.stack[fp + i] = s;
            self.vstack[fp + i] = v;
        }
        Ok(())
    }

    /// The type of `func`, which the host's functions are asked for at each call.
    fn signature(&mut self, func: &WasmFunc<'scope>) -> Arc<WasmFuncType> {
        if let Some((_, ty)) = self.signatures.iter().find(|(canon, _)| *canon == func.canon) {
            return Arc::clone(ty);
        }
        let ty = Arc::new(self.func_type(func));
        if self.signatures.len() == SIGNATURES {
            self.signatures.clear();
        }
        self.signatures.push((func.canon, Arc::clone(&ty)));
        ty
    }

    /// `frames` are all there are on the stack, and have nothing under way but their calls.
    fn call_host(&mut self, func: &'scope WasmFunc<'scope>, ty: &WasmFuncType, args: &[(u64, u128)], frames: &mut Vec<Activation<'scope>>) -> WasmResults {
        let Some(mut running) = self.running.take() else { return self.host.call(self.mc, func, ty, args) };
        running.types = Some(self.types);
        core::mem::swap(&mut running.frames, frames);
        core::mem::swap(&mut running.stack, &mut self.stack);
        let (r, mut running) = self.host.call_kept(self.mc, func, ty, args, running);
        core::mem::swap(&mut running.frames, frames);
        core::mem::swap(&mut running.stack, &mut self.stack);
        self.types = running.types.take().unwrap_or(self.types);
        self.running = Some(running);
        r
    }

    fn frame(&mut self, instance: &'scope WasmInstance<'scope>, code: Arc<Code>, fp: usize) -> Activation<'scope> {
        let end = fp + code.registers as usize;
        self.reserve(end);
        self.stack[fp + code.params as usize..end].fill(0);
        self.vstack[fp + code.params as usize..end].fill(0);
        Activation { instance, code, fp, pc: 0 }
    }

    fn table_init(mc: &Mutation<'scope>, instance: &'scope WasmInstance<'scope>, table: u32, elem: u32, d: u64, s: u64, n: u64) -> Result<(), WasmTrap> {
        let items = instance.elem(elem as usize);
        let cells = instance.table(table as usize).cells();
        let (d, s, n) = (usize::try_from(d).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
        if s.checked_add(n).is_none_or(|e| e > items.len()) || d.checked_add(n).is_none_or(|e| e > cells.len()) {
            return Err(WasmTrap::OutOfBoundsTable);
        }
        for (c, i) in cells[d..d + n].iter().zip(&items[s..s + n]) {
            c.set(mc.gc_scope(), i.get());
        }
        Ok(())
    }

    fn memory_init(instance: &WasmInstance<'_>, memory: u32, data: u32, d: u64, s: u64, n: u64) -> Result<(), WasmTrap> {
        let m = instance.memory(memory as usize);
        let bytes = instance.data(data as usize);
        let (s, n) = (usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
        let d = usize::try_from(m.index(d)).unwrap_or(usize::MAX);
        let mem = m.data();
        if s.checked_add(n).is_none_or(|e| e > bytes.len()) || d.checked_add(n).is_none_or(|e| e > mem.len()) {
            return Err(WasmTrap::OutOfBoundsMemory);
        }
        mem[d..d + n].copy_from_slice(&bytes[s..s + n]);
        Ok(())
    }

    pub fn grow_memory(mc: &Mutation<'scope>, memory: &WasmMemory<'scope>, delta: u64) -> u64 {
        Self::grow(mc, memory, delta, None)
    }

    pub fn grow_memory_within(mc: &Mutation<'scope>, memory: &WasmMemory<'scope>, delta: u64, limits: &Limits<'_>) -> u64 {
        Self::grow(mc, memory, delta, Some(limits))
    }

    fn grow(mc: &Mutation<'scope>, memory: &WasmMemory<'scope>, delta: u64, limits: Option<&Limits<'_>>) -> u64 {
        let old = memory.pages();
        let Some(len) = old.checked_add(delta).and_then(|n| WasmMemory::byte_len(&memory.ty, n)) else { return u64::MAX };
        let grown = match limits {
            Some(limits) => memory.bytes.resize_within(len, mc, limits),
            None => memory.bytes.resize(len),
        };
        if !grown {
            return u64::MAX;
        }
        js::Js::detach(mc, memory);
        old
    }

    pub fn grow_table(mc: &Mutation<'scope>, table: &WasmTable<'scope>, init: u64, delta: u64) -> u64 {
        Self::table_grown(mc, table, init, delta, None)
    }

    pub fn grow_table_within(mc: &Mutation<'scope>, table: &WasmTable<'scope>, init: u64, delta: u64, limits: &Limits<'_>) -> u64 {
        Self::table_grown(mc, table, init, delta, Some(limits))
    }

    fn table_grown(mc: &Mutation<'scope>, table: &WasmTable<'scope>, init: u64, delta: u64, limits: Option<&Limits<'_>>) -> u64 {
        let old = u64::try_from(table.cells().len()).unwrap_or(0);
        let limit = table.ty.limits.max.unwrap_or(u64::from(u32::MAX)).min(MAX_TABLE);
        match old.checked_add(delta) {
            Some(_) if delta == 0 => old,
            Some(n) if n <= limit => {
                let (Ok(len), Ok(most)) = (usize::try_from(n), usize::try_from(limit)) else { return u64::MAX };
                if table.grow(mc, limits, len, most, init) { old } else { u64::MAX }
            }
            _ => u64::MAX,
        }
    }

    fn callee(&self, instance: &WasmInstance<'scope>, type_index: OperandValue, r: u64) -> Result<&'scope WasmFunc<'scope>, WasmTrap> {
        let f = Ptr::get::<WasmFunc<'scope>>(r).ok_or(WasmTrap::UninitializedElement)?;
        if self.registry().sub(f.canon, instance.ty(type_index)) { Ok(f) } else { Err(WasmTrap::IndirectCallTypeMismatch) }
    }

    fn throw(&mut self, instance: &WasmInstance<'scope>, tag: OperandValue, base: usize) -> WasmTrap {
        let tag = instance.tags[usize::try_from(tag).unwrap_or(0)].get();
        let Some(tag) = tag else { return WasmTrap::Unsupported };
        let layout = self.tag_layout(tag.get());
        let w = WasmObject::exception(self.mc, self.limits.as_ref(), tag, &layout);
        if let Some(obj) = WasmObject::get(w) {
            for (i, &f) in layout.fields.iter().enumerate() {
                obj.write(self.mc, f, 0, &layout, (self.stack[base + i], self.vstack[base + i]));
            }
        }
        self.thrown = w;
        WasmTrap::Exception
    }

    pub fn exception(&self, tag: ScopeLocal<'scope, WasmTag<'scope>>, payload: &[(u64, u128)]) -> u64 {
        let layout = self.tag_layout(tag.get());
        let w = WasmObject::exception(self.mc, self.limits.as_ref(), tag, &layout);
        if let Some(obj) = WasmObject::get(w) {
            for (&f, &v) in layout.fields.iter().zip(payload) {
                obj.write(self.mc, f, 0, &layout, v);
            }
        }
        w
    }

    pub fn exception_tag(w: u64) -> Option<ScopeLocal<'scope, WasmTag<'scope>>> {
        WasmObject::get(w).and_then(|o| Ptr::local(o.aux()))
    }

    pub fn exception_payload(&self, w: u64) -> Vec<(u64, u128)> {
        let Some(o) = WasmObject::get(w) else { return Vec::new() };
        let Some(tag) = Ptr::get::<WasmTag<'_>>(o.aux()) else { return Vec::new() };
        let layout = self.tag_layout(tag);
        layout.fields.iter().map(|&f| o.read(f, 0, &layout)).collect()
    }

    fn tag_layout(&self, tag: &WasmTag<'_>) -> Layout {
        match &self.registry().get(tag.canon).sub.composite {
            WasmCompositeType::Func(f) => {
                let storages: Vec<WasmStorageType> = f.params.iter().map(|&p| WasmStorageType::Val(p)).collect();
                storages.iter().collect()
            }
            _ => Layout::default(),
        }
    }

    fn catch(&mut self, frames: &mut Vec<Activation<'scope>>) -> bool {
        let Some(exn) = WasmObject::get(self.thrown) else { return false };
        let tag = exn.aux();
        while let Some(f) = frames.last_mut() {
            let at = f.pc.checked_sub(1).and_then(|i| f.code.ops.get(i)).map_or(u32::MAX, |d| u32::try_from(d.offset).unwrap_or(u32::MAX));
            let inst = f.instance;
            let mut deepest = u32::MAX;
            let around = f.code.handlers.iter().filter(|h| h.start <= at && at < h.end).filter(|h| {
                let asked = h.depth <= deepest;
                if asked && let Some(to) = h.delegate {
                    deepest = to;
                }
                asked
            });
            let found = around.flat_map(|h| h.catches.iter()).find(|c| match c.kind {
                WasmCatchKind::Catch | WasmCatchKind::CatchRef => inst.tags[c.tag as usize].get().is_some_and(|t| Ptr::of(t) == tag),
                WasmCatchKind::CatchAll | WasmCatchKind::CatchAllRef => true,
            });
            if let Some(&c) = found {
                let thrown = core::mem::take(&mut self.thrown);
                let (fp, pc) = (f.fp, f.code.at[c.target as usize] as usize);
                f.pc = pc;
                let mut land = fp + c.land as usize;
                if matches!(c.kind, WasmCatchKind::Catch | WasmCatchKind::CatchRef) {
                    for (s, v) in self.exception_payload(thrown) {
                        self.stack[land] = s;
                        self.vstack[land] = v;
                        land += 1;
                    }
                }
                if matches!(c.kind, WasmCatchKind::CatchRef | WasmCatchKind::CatchAllRef) {
                    self.stack[land] = thrown;
                    self.vstack[land] = 0;
                }
                return true;
            }
            frames.pop();
        }
        false
    }

    fn step(&mut self, act: Activation<'scope>) -> Result<(), WasmTrap> {
        let start = act.pc;
        let mut frames: Vec<Activation<'scope>> = vec![act];
        loop {
            match self.run(&mut frames, Some(start)) {
                Err(WasmTrap::Exception) if self.catch(&mut frames) => {}
                r => return r,
            }
        }
    }

    fn call(&mut self, frame: Activation<'scope>) -> Result<(), WasmTrap> {
        let mut frames: Vec<Activation<'scope>> = vec![frame];
        loop {
            match self.run(&mut frames, None) {
                Err(WasmTrap::Exception) if self.catch(&mut frames) => {}
                r => return r,
            }
        }
    }

    pub fn test(&self, instance: &WasmInstance<'_>, w: u64, ht: OperandValue, nullable: bool) -> bool {
        let heap = match j8bytecode::WasmHeapType::from(ht) {
            j8bytecode::WasmHeapType::Concrete(i) => j8bytecode::WasmHeapType::Concrete(instance.ty(i as usize)),
            h => h,
        };
        self.matches(w, heap, nullable)
    }

    pub fn matches(&self, w: u64, heap: j8bytecode::WasmHeapType, nullable: bool) -> bool {
        use j8bytecode::WasmHeapType as H;
        let types = self.registry();
        let h = types.hierarchy(heap);
        let actual = match Word::decode(w, h) {
            Word::Null => return nullable,
            Word::I31(_) => H::I31,
            Word::Host(_) | Word::Js(_) => return matches!(heap, H::Any | H::Extern),
            Word::Func(w) => Ptr::get::<WasmFunc<'_>>(w).map_or(H::None, |f| H::Concrete(f.canon)),
            Word::Object(w) => match h {
                Hierarchy::Exn => H::Exn,
                Hierarchy::Extern => H::Extern,
                _ => match WasmObject::get(w) {
                    Some(o) if o.is_box() => return matches!(heap, H::Any | H::Extern),
                    Some(o) => H::Concrete(o.head()),
                    None => H::None,
                },
            },
        };
        match h {
            Hierarchy::Extern => heap == H::Extern,
            Hierarchy::Exn => heap == H::Exn,
            _ => types.heap_sub(actual, heap),
        }
    }

    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        reason = "the interpreter loop: one arm per bytecode, with WebAssembly's wrapping and bit-level numeric semantics"
    )]
    fn run(&mut self, frames: &mut Vec<Activation<'scope>>, mut single: Option<usize>) -> Result<(), WasmTrap> {
        let mc = self.mc;
        macro_rules! r {
            ($f:expr, $o:expr) => {
                self.stack[$f.fp + $o as usize]
            };
        }
        macro_rules! load {
            ($f:expr, $o:expr, $n:expr, |$b:ident| $e:expr) => {{
                let m = $f.instance.memory($o[2]);
                let at = m.address(r!($f, $o[1]), $o[3], $n)?;
                let mut $b = [0u8; $n];
                $b.copy_from_slice(&m.data()[at..at + $n]);
                r!($f, $o[0]) = $e;
            }};
        }
        macro_rules! store {
            ($f:expr, $o:expr, $n:expr) => {{
                let m = $f.instance.memory($o[2]);
                let at = m.address(r!($f, $o[0]), $o[3], $n)?;
                let v = r!($f, $o[1]).to_le_bytes();
                m.data()[at..at + $n].copy_from_slice(&v[..$n]);
            }};
        }
        let i32s = |v: i32| u64::from(v.cast_unsigned());
        let u32s = |v: u32| u64::from(v);
        while !frames.is_empty() {
            if single.is_some_and(|s| frames.len() == 1 && frames[0].pc != s) {
                return Ok(());
            }
            let Some(f) = frames.last_mut() else { break };
            let Some(d) = f.code.ops.get(f.pc) else { return Err(WasmTrap::Unsupported) };
            let d: &Decoded<WasmBytecode> = d;
            let o = d.operands;
            let at = f.pc;
            f.pc += 1;
            match d.bytecode {
                WasmBytecode::Jump | WasmBytecode::JumpIfZero | WasmBytecode::JumpIfNonZero => {
                    let taken = match d.bytecode {
                        WasmBytecode::Jump => true,
                        WasmBytecode::JumpIfZero => Slot(r!(f, o[0])).u32() == 0,
                        _ => Slot(r!(f, o[0])).u32() != 0,
                    };
                    if taken {
                        f.pc = f.code.target(d, if d.bytecode == WasmBytecode::Jump { o[0] } else { o[1] });
                        if f.pc <= at {
                            self.tick()?;
                            if single.is_none() && self.tier.is_some() {
                                WasmJit::osr(self, frames)?;
                            }
                        }
                    }
                }
                WasmBytecode::BrOnNull | WasmBytecode::BrOnNonNull => {
                    if (r!(f, o[0]) == 0) == (d.bytecode == WasmBytecode::BrOnNull) {
                        f.pc = f.code.target(d, o[1]);
                        if f.pc <= at {
                            self.tick()?;
                        }
                    }
                }
                WasmBytecode::BrTable => {
                    let idx = Slot(r!(f, o[0])).u32() as usize;
                    let table = &f.code.tables[usize::try_from(o[1]).unwrap_or(0)];
                    let byte = table[idx.min(table.len() - 1)] as usize;
                    f.pc = f.code.at[byte] as usize;
                    if f.pc <= at {
                        self.tick()?;
                    }
                }
                WasmBytecode::Mov => self.copy(f.fp + o[1] as usize, f.fp + o[0] as usize, 1),
                WasmBytecode::Unreachable => return Err(WasmTrap::Unreachable),
                WasmBytecode::Return => {
                    let (fp, first, n) = (f.fp, f.fp + o[0] as usize, o[1] as usize);
                    self.copy(first, fp, n);
                    frames.pop();
                }
                WasmBytecode::CallFunction | WasmBytecode::ReturnCall | WasmBytecode::CallIndirect | WasmBytecode::ReturnCallIndirect | WasmBytecode::CallRef | WasmBytecode::ReturnCallRef => {
                    self.tick()?;
                    let inst = f.instance;
                    let (target, base) = match d.bytecode {
                        WasmBytecode::CallFunction | WasmBytecode::ReturnCall => (inst.func(o[0]), o[1]),
                        WasmBytecode::CallIndirect | WasmBytecode::ReturnCallIndirect => {
                            let t = inst.table(o[1]);
                            let i = t.index(r!(f, o[2]));
                            let e = t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::UndefinedElement)?.get();
                            (self.callee(inst, o[0], e)?, o[3])
                        }
                        _ => (Ptr::get::<WasmFunc<'scope>>(r!(f, o[1])).ok_or(WasmTrap::NullReference)?, o[2]),
                    };
                    let tail = matches!(d.bytecode, WasmBytecode::ReturnCall | WasmBytecode::ReturnCallIndirect | WasmBytecode::ReturnCallRef);
                    let mut fp = f.fp + base as usize;
                    if tail {
                        let n = self.func_type(target).params.len();
                        self.copy(fp, f.fp, n);
                        fp = f.fp;
                        frames.pop();
                        if frames.is_empty() {
                            single = None;
                        }
                    }
                    match target.instance.get() {
                        None => self.host(target, fp, frames)?,
                        Some(i) => {
                            if frames.len() >= MAX_DEPTH {
                                return Err(WasmTrap::CallStackExhausted);
                            }
                            let i = i.get();
                            let code = i.module.code(target.index);
                            if let Some(m) = WasmJit::jitted(self, &code) {
                                WasmJit::machine(self, m.call, i, &code, fp)?;
                            } else {
                                let a = self.frame(i, code, fp);
                                frames.push(a);
                            }
                        }
                    }
                }
                WasmBytecode::Select => {
                    let from = if Slot(r!(f, o[3])).u32() != 0 { o[1] } else { o[2] };
                    self.copy(f.fp + from as usize, f.fp + o[0] as usize, 1);
                }
                WasmBytecode::GlobalGet => {
                    let (s, v) = f.instance.global(o[1]).get();
                    r!(f, o[0]) = s;
                    self.vstack[f.fp + o[0] as usize] = v;
                }
                WasmBytecode::GlobalSet => {
                    let at = f.fp + o[1] as usize;
                    f.instance.global(o[0]).set(mc, (self.stack[at], self.vstack[at]));
                }
                WasmBytecode::TableGet => {
                    let t = f.instance.table(o[2]);
                    let i = t.index(r!(f, o[1]));
                    r!(f, o[0]) = t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::OutOfBoundsTable)?.get();
                }
                WasmBytecode::TableSet => {
                    let t = f.instance.table(o[2]);
                    let i = t.index(r!(f, o[0]));
                    let v = r!(f, o[1]);
                    t.cells().get(usize::try_from(i).unwrap_or(usize::MAX)).ok_or(WasmTrap::OutOfBoundsTable)?.set(mc.gc_scope(), v);
                }
                WasmBytecode::TableSize => r!(f, o[0]) = f.instance.table(o[1]).cells().len() as u64,
                WasmBytecode::TableGrow => {
                    let t = f.instance.table(o[3]);
                    let (init, n) = (r!(f, o[1]), t.index(r!(f, o[2])));
                    let old = Self::table_grown(mc, t, init, n, self.limits.as_ref());
                    r!(f, o[0]) = t.index(old);
                }
                WasmBytecode::TableFill => {
                    let t = f.instance.table(o[1]);
                    let base = f.fp + o[0] as usize;
                    let (i, v, n) = (t.index(self.stack[base]), self.stack[base + 1], t.index(self.stack[base + 2]));
                    let (i, n) = (usize::try_from(i).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let cells = t.cells();
                    if i.checked_add(n).is_none_or(|e| e > cells.len()) {
                        return Err(WasmTrap::OutOfBoundsTable);
                    }
                    for c in &cells[i..i + n] {
                        c.set(mc.gc_scope(), v);
                    }
                }
                WasmBytecode::TableCopy => {
                    let (dt, st) = (f.instance.table(o[3]), f.instance.table(o[4]));
                    let (dd, s, n) = (dt.index(r!(f, o[0])), st.index(r!(f, o[1])), r!(f, o[2]));
                    let n = if dt.ty.table64 && st.ty.table64 { n } else { n & u64::from(u32::MAX) };
                    let (dd, s, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let (dst, src) = (dt.cells(), st.cells());
                    if s.checked_add(n).is_none_or(|e| e > src.len()) || dd.checked_add(n).is_none_or(|e| e > dst.len()) {
                        return Err(WasmTrap::OutOfBoundsTable);
                    }
                    let words: Vec<u64> = src[s..s + n].iter().map(WordSlot::get).collect();
                    for (c, w) in dst[dd..dd + n].iter().zip(words) {
                        c.set(mc.gc_scope(), w);
                    }
                }
                WasmBytecode::TableInit => {
                    let t = f.instance.table(o[3]);
                    let (dd, s, n) = (t.index(r!(f, o[0])), Slot(r!(f, o[1])).u32(), Slot(r!(f, o[2])).u32());
                    Self::table_init(mc, f.instance, u32::try_from(o[3]).unwrap_or(0), u32::try_from(o[4]).unwrap_or(0), dd, u64::from(s), u64::from(n))?;
                }
                WasmBytecode::ElemDrop => f.instance.elems[o[0] as usize].set(mc.gc_scope(), None),
                WasmBytecode::DataDrop => f.instance.data[o[0] as usize].set(true),
                WasmBytecode::Throw => {
                    let (inst, base) = (f.instance, f.fp + o[1] as usize);
                    return Err(self.throw(inst, o[0], base));
                }
                WasmBytecode::ThrowRef => {
                    let w = r!(f, o[0]);
                    if w == 0 {
                        return Err(WasmTrap::NullReference);
                    }
                    self.thrown = w;
                    return Err(WasmTrap::Exception);
                }
                WasmBytecode::BrOnCast | WasmBytecode::BrOnCastFail => {
                    let ok = self.test(f.instance, r!(f, o[0]), o[3], o[1] & FLAG_TO_NULLABLE != 0);
                    if ok == (d.bytecode == WasmBytecode::BrOnCast) {
                        f.pc = f.code.target(d, o[4]);
                        if f.pc <= at {
                            self.tick()?;
                        }
                    }
                }
                WasmBytecode::MemoryInit => {
                    let base = f.fp + o[0] as usize;
                    let (dd, s, n) = (self.stack[base], Slot(self.stack[base + 1]).u32(), Slot(self.stack[base + 2]).u32());
                    Self::memory_init(f.instance, u32::try_from(o[1]).unwrap_or(0), u32::try_from(o[2]).unwrap_or(0), dd, u64::from(s), u64::from(n))?;
                }
                WasmBytecode::MemoryCopy => {
                    let (dm, sm) = (f.instance.memory(o[1]), f.instance.memory(o[2]));
                    let base = f.fp + o[0] as usize;
                    let (dd, s, n) = (dm.index(self.stack[base]), sm.index(self.stack[base + 1]), self.stack[base + 2]);
                    let n = if dm.ty.memory64 && sm.ty.memory64 { n } else { n & u64::from(u32::MAX) };
                    let (dd, s, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(s).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    if s.checked_add(n).is_none_or(|e| e > sm.data().len()) || dd.checked_add(n).is_none_or(|e| e > dm.data().len()) {
                        return Err(WasmTrap::OutOfBoundsMemory);
                    }
                    if core::ptr::eq(dm, sm) {
                        dm.data().copy_within(s..s + n, dd);
                    } else {
                        let src: Vec<u8> = sm.data()[s..s + n].to_vec();
                        dm.data()[dd..dd + n].copy_from_slice(&src);
                    }
                }
                WasmBytecode::MemoryFill => {
                    let m = f.instance.memory(o[1]);
                    let base = f.fp + o[0] as usize;
                    let (dd, v, n) = (m.index(self.stack[base]), self.stack[base + 1] as u8, m.index(self.stack[base + 2]));
                    let (dd, n) = (usize::try_from(dd).unwrap_or(usize::MAX), usize::try_from(n).unwrap_or(usize::MAX));
                    let mem = m.data();
                    if dd.checked_add(n).is_none_or(|e| e > mem.len()) {
                        return Err(WasmTrap::OutOfBoundsMemory);
                    }
                    mem[dd..dd + n].fill(v);
                }
                WasmBytecode::MemorySize => r!(f, o[0]) = f.instance.memory(o[1]).pages(),
                WasmBytecode::MemoryGrow => {
                    let m = f.instance.memory(o[2]);
                    let n = m.index(r!(f, o[1]));
                    let old = Self::grow(mc, m, n, self.limits.as_ref());
                    if old == u64::MAX {
                        self.poll()?;
                    }
                    r!(f, o[0]) = m.index(old);
                }
                WasmBytecode::I32Const | WasmBytecode::F32Const => r!(f, o[0]) = u32s(o[1] as u32),
                WasmBytecode::I64Const => r!(f, o[0]) = o[1] as u64,
                WasmBytecode::I64ConstPool | WasmBytecode::F64Const => {
                    r!(f, o[0]) = f.code.bits[o[1] as usize];
                }
                WasmBytecode::RefNull => r!(f, o[0]) = 0,
                WasmBytecode::RefFunc => r!(f, o[0]) = f.instance.funcs[o[1] as usize].get().map_or(0, Ptr::of),
                WasmBytecode::I32LoadMem | WasmBytecode::F32LoadMem => load!(f, o, 4, |x| u32s(u32::from_le_bytes(x))),
                WasmBytecode::I64LoadMem | WasmBytecode::F64LoadMem => load!(f, o, 8, |x| u64::from_le_bytes(x)),
                WasmBytecode::I32LoadMem8S => load!(f, o, 1, |x| i32s(i32::from(x[0] as i8))),
                WasmBytecode::I32LoadMem8U | WasmBytecode::I64LoadMem8U => load!(f, o, 1, |x| u64::from(x[0])),
                WasmBytecode::I32LoadMem16S => load!(f, o, 2, |x| i32s(i32::from(i16::from_le_bytes(x)))),
                WasmBytecode::I32LoadMem16U | WasmBytecode::I64LoadMem16U => load!(f, o, 2, |x| u64::from(u16::from_le_bytes(x))),
                WasmBytecode::I64LoadMem8S => load!(f, o, 1, |x| i64::from(x[0] as i8) as u64),
                WasmBytecode::I64LoadMem16S => load!(f, o, 2, |x| i64::from(i16::from_le_bytes(x)) as u64),
                WasmBytecode::I64LoadMem32S => load!(f, o, 4, |x| i64::from(i32::from_le_bytes(x)) as u64),
                WasmBytecode::I64LoadMem32U => load!(f, o, 4, |x| u64::from(u32::from_le_bytes(x))),
                WasmBytecode::I32StoreMem | WasmBytecode::F32StoreMem | WasmBytecode::I64StoreMem32 => store!(f, o, 4),
                WasmBytecode::I64StoreMem | WasmBytecode::F64StoreMem => store!(f, o, 8),
                WasmBytecode::I32StoreMem8 | WasmBytecode::I64StoreMem8 => store!(f, o, 1),
                WasmBytecode::I32StoreMem16 | WasmBytecode::I64StoreMem16 => store!(f, o, 2),
                b if b.page_prefix().is_none() && (b as u16) >> 8 == 1 => {
                    simd::Vector { store: self, fp: f.fp, instance: f.instance }.run(d, &f.code.bits)?;
                }
                b if (b as u16) >> 8 == 2 => atomic::Atomic { store: self, fp: f.fp, instance: f.instance }.run(d)?,
                WasmBytecode::StructNew
                | WasmBytecode::StructNewDefault
                | WasmBytecode::StructGet
                | WasmBytecode::StructGetS
                | WasmBytecode::StructGetU
                | WasmBytecode::StructSet
                | WasmBytecode::ArrayNew
                | WasmBytecode::ArrayNewDefault
                | WasmBytecode::ArrayNewFixed
                | WasmBytecode::ArrayNewData
                | WasmBytecode::ArrayNewElem
                | WasmBytecode::ArrayGet
                | WasmBytecode::ArrayGetS
                | WasmBytecode::ArrayGetU
                | WasmBytecode::ArraySet
                | WasmBytecode::ArrayLen
                | WasmBytecode::ArrayFill
                | WasmBytecode::ArrayCopy
                | WasmBytecode::ArrayInitData
                | WasmBytecode::ArrayInitElem
                | WasmBytecode::RefTest
                | WasmBytecode::RefTestNull
                | WasmBytecode::RefCast
                | WasmBytecode::RefCastNull
                | WasmBytecode::AnyConvertExtern
                | WasmBytecode::ExternConvertAny
                | WasmBytecode::RefI31
                | WasmBytecode::I31GetS
                | WasmBytecode::I31GetU => {
                    Objects { store: self, fp: f.fp, instance: f.instance }.run(d)?;
                }
                op => match WasmScalar::eval(op, r!(f, o[1]), self.stack.get(f.fp + o.all()[2] as usize).copied().unwrap_or(0))? {
                    Some(v) => r!(f, o[0]) = v,
                    None => return Err(WasmTrap::Unsupported),
                },
            }
        }
        Ok(())
    }
}

pub struct WasmScalar;

trait Truncate: Copy + PartialOrd {
    fn nan(self) -> bool;
    fn whole(self) -> Self;
}

impl Truncate for f32 {
    fn nan(self) -> bool {
        self.is_nan()
    }

    fn whole(self) -> Self {
        self.trunc()
    }
}

impl Truncate for f64 {
    fn nan(self) -> bool {
        self.is_nan()
    }

    fn whole(self) -> Self {
        self.trunc()
    }
}

impl WasmScalar {
    pub fn handles(op: WasmBytecode) -> bool {
        !matches!(Self::eval(op, 0, 1), Ok(None) | Err(WasmTrap::Unsupported))
    }

    fn trunc<T: Truncate>(x: T, lo: T, hi: T, out: impl FnOnce(T) -> u64) -> Result<u64, WasmTrap> {
        if x.nan() {
            return Err(WasmTrap::InvalidConversion);
        }
        let t = x.whole();
        if !(t > lo && t < hi) {
            return Err(WasmTrap::IntegerOverflow);
        }
        Ok(out(t))
    }

    #[inline]
    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        clippy::cast_precision_loss,
        clippy::float_cmp,
        reason = "one arm per scalar bytecode, with WebAssembly's wrapping and bit-level numeric semantics"
    )]
    pub fn eval(op: WasmBytecode, x0: u64, y0: u64) -> Result<Option<u64>, WasmTrap> {
        let i32s = |v: i32| u64::from(v.cast_unsigned());
        let u32s = |v: u32| u64::from(v);
        let f32s = |v: f32| u64::from(v.to_bits());
        let f64s = |v: f64| v.to_bits();
        let b = |v: bool| u64::from(v);
        Ok(Some(match op {
            WasmBytecode::RefIsNull => b(x0 == 0),
            WasmBytecode::RefAsNonNull => {
                let v = x0;
                if v == 0 {
                    return Err(WasmTrap::NullReference);
                }
                v
            }
            WasmBytecode::I32Add => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_add(y))
            }
            WasmBytecode::I32Sub => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_sub(y))
            }
            WasmBytecode::I32Mul => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_mul(y))
            }
            WasmBytecode::I32DivS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                i32s(x.checked_div(y).ok_or(WasmTrap::IntegerOverflow)?)
            }
            WasmBytecode::I32DivU | WasmBytecode::I32RemU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                u32s(if op == WasmBytecode::I32DivU { x / y } else { x % y })
            }
            WasmBytecode::I32RemS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                i32s(x.wrapping_rem(y))
            }
            WasmBytecode::I32And => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x & y)
            }
            WasmBytecode::I32Ior => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x | y)
            }
            WasmBytecode::I32Xor => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x ^ y)
            }
            WasmBytecode::I32Shl => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.wrapping_shl(y))
            }
            WasmBytecode::I32ShrS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                i32s(x.wrapping_shr(y.cast_unsigned()))
            }
            WasmBytecode::I32ShrU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.wrapping_shr(y))
            }
            WasmBytecode::I32Rol => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.rotate_left(y % 32))
            }
            WasmBytecode::I32Ror => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s(x.rotate_right(y % 32))
            }
            WasmBytecode::I32Clz => {
                let x = Slot(x0).u32();
                u32s(x.leading_zeros())
            }
            WasmBytecode::I32Ctz => {
                let x = Slot(x0).u32();
                u32s(x.trailing_zeros())
            }
            WasmBytecode::I32Popcnt => {
                let x = Slot(x0).u32();
                u32s(x.count_ones())
            }
            WasmBytecode::I32Eqz => {
                let x = Slot(x0).u32();
                b(x == 0)
            }
            WasmBytecode::I32Eq => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x == y)
            }
            WasmBytecode::I32Ne => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x != y)
            }
            WasmBytecode::I32LtS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x < y)
            }
            WasmBytecode::I32LtU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x < y)
            }
            WasmBytecode::I32GtS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x > y)
            }
            WasmBytecode::I32GtU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x > y)
            }
            WasmBytecode::I32LeS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x <= y)
            }
            WasmBytecode::I32LeU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x <= y)
            }
            WasmBytecode::I32GeS => {
                let (x, y) = (Slot(x0).i32(), Slot(y0).i32());
                b(x >= y)
            }
            WasmBytecode::I32GeU => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                b(x >= y)
            }
            WasmBytecode::I64Add => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_add(y) as u64
            }
            WasmBytecode::I64Sub => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_sub(y) as u64
            }
            WasmBytecode::I64Mul => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_mul(y) as u64
            }
            WasmBytecode::I64DivS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                x.checked_div(y).ok_or(WasmTrap::IntegerOverflow)? as u64
            }
            WasmBytecode::I64DivU | WasmBytecode::I64RemU => {
                let (x, y) = (x0, y0);
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                if op == WasmBytecode::I64DivU { x / y } else { x % y }
            }
            WasmBytecode::I64RemS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                if y == 0 {
                    return Err(WasmTrap::IntegerDivideByZero);
                }
                x.wrapping_rem(y) as u64
            }
            WasmBytecode::I64And => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x & y
            }
            WasmBytecode::I64Ior => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x | y
            }
            WasmBytecode::I64Xor => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x ^ y
            }
            WasmBytecode::I64Shl => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.wrapping_shl(y as u32)
            }
            WasmBytecode::I64ShrS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                x.wrapping_shr(y as u32) as u64
            }
            WasmBytecode::I64ShrU => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.wrapping_shr(y as u32)
            }
            WasmBytecode::I64Rol => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.rotate_left((y % 64) as u32)
            }
            WasmBytecode::I64Ror => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                x.rotate_right((y % 64) as u32)
            }
            WasmBytecode::I64Clz => {
                let x = Slot(x0).u64();
                u64::from(x.leading_zeros())
            }
            WasmBytecode::I64Ctz => {
                let x = Slot(x0).u64();
                u64::from(x.trailing_zeros())
            }
            WasmBytecode::I64Popcnt => {
                let x = Slot(x0).u64();
                u64::from(x.count_ones())
            }
            WasmBytecode::I64Eqz => {
                let x = Slot(x0).u64();
                b(x == 0)
            }
            WasmBytecode::I64Eq | WasmBytecode::RefEq => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x == y)
            }
            WasmBytecode::I64Ne => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x != y)
            }
            WasmBytecode::I64LtS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x < y)
            }
            WasmBytecode::I64LtU => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x < y)
            }
            WasmBytecode::I64GtS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x > y)
            }
            WasmBytecode::I64GtU => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x > y)
            }
            WasmBytecode::I64LeS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x <= y)
            }
            WasmBytecode::I64LeU => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x <= y)
            }
            WasmBytecode::I64GeS => {
                let (x, y) = (Slot(x0).i64(), Slot(y0).i64());
                b(x >= y)
            }
            WasmBytecode::I64GeU => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                b(x >= y)
            }
            WasmBytecode::F32Eq => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x == y)
            }
            WasmBytecode::F32Ne => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x != y)
            }
            WasmBytecode::F32Lt => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x < y)
            }
            WasmBytecode::F32Gt => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x > y)
            }
            WasmBytecode::F32Le => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x <= y)
            }
            WasmBytecode::F32Ge => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                b(x >= y)
            }
            WasmBytecode::F64Eq => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x == y)
            }
            WasmBytecode::F64Ne => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x != y)
            }
            WasmBytecode::F64Lt => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x < y)
            }
            WasmBytecode::F64Gt => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x > y)
            }
            WasmBytecode::F64Le => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x <= y)
            }
            WasmBytecode::F64Ge => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                b(x >= y)
            }
            WasmBytecode::F32Abs => {
                let x = Slot(x0).u32();
                u32s(x & 0x7fff_ffff)
            }
            WasmBytecode::F32Neg => {
                let x = Slot(x0).u32();
                u32s(x ^ 0x8000_0000)
            }
            WasmBytecode::F32Ceil => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.ceil() })
            }
            WasmBytecode::F32Floor => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.floor() })
            }
            WasmBytecode::F32Trunc => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.trunc() })
            }
            WasmBytecode::F32NearestInt => {
                let x = Slot(x0).f32();
                f32s(if x.is_nan() { x + x } else { x.round_ties_even() })
            }
            WasmBytecode::F32Sqrt => {
                let x = Slot(x0).f32();
                f32s(x.sqrt())
            }
            WasmBytecode::F32Add => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x + y)
            }
            WasmBytecode::F32Sub => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x - y)
            }
            WasmBytecode::F32Mul => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x * y)
            }
            WasmBytecode::F32Div => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(x / y)
            }
            WasmBytecode::F32Min => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(Float::min32(x, y))
            }
            WasmBytecode::F32Max => {
                let (x, y) = (Slot(x0).f32(), Slot(y0).f32());
                f32s(Float::max32(x, y))
            }
            WasmBytecode::F32CopySign => {
                let (x, y) = (Slot(x0).u32(), Slot(y0).u32());
                u32s((x & 0x7fff_ffff) | (y & 0x8000_0000))
            }
            WasmBytecode::F64Abs => {
                let x = Slot(x0).u64();
                x & 0x7fff_ffff_ffff_ffff
            }
            WasmBytecode::F64Neg => {
                let x = Slot(x0).u64();
                x ^ 0x8000_0000_0000_0000
            }
            WasmBytecode::F64Ceil => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.ceil() })
            }
            WasmBytecode::F64Floor => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.floor() })
            }
            WasmBytecode::F64Trunc => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.trunc() })
            }
            WasmBytecode::F64NearestInt => {
                let x = Slot(x0).f64();
                f64s(if x.is_nan() { x + x } else { x.round_ties_even() })
            }
            WasmBytecode::F64Sqrt => {
                let x = Slot(x0).f64();
                f64s(x.sqrt())
            }
            WasmBytecode::F64Add => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x + y)
            }
            WasmBytecode::F64Sub => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x - y)
            }
            WasmBytecode::F64Mul => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x * y)
            }
            WasmBytecode::F64Div => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(x / y)
            }
            WasmBytecode::F64Min => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(Float::min64(x, y))
            }
            WasmBytecode::F64Max => {
                let (x, y) = (Slot(x0).f64(), Slot(y0).f64());
                f64s(Float::max64(x, y))
            }
            WasmBytecode::F64CopySign => {
                let (x, y) = (Slot(x0).u64(), Slot(y0).u64());
                (x & 0x7fff_ffff_ffff_ffff) | (y & 0x8000_0000_0000_0000)
            }
            WasmBytecode::I32ConvertI64 => {
                let x = Slot(x0).u64();
                x & u64::from(u32::MAX)
            }
            WasmBytecode::I32SConvertF32 => Self::trunc(Slot(x0).f32(), -2_147_483_904.0_f32, 2_147_483_648.0_f32, |t| i32s(t as i32))?,
            WasmBytecode::I32UConvertF32 => Self::trunc(Slot(x0).f32(), -1.0_f32, 4_294_967_296.0_f32, |t| u32s(t as u32))?,
            WasmBytecode::I32SConvertF64 => Self::trunc(Slot(x0).f64(), -2_147_483_649.0_f64, 2_147_483_648.0_f64, |t| i32s(t as i32))?,
            WasmBytecode::I32UConvertF64 => Self::trunc(Slot(x0).f64(), -1.0_f64, 4_294_967_296.0_f64, |t| u32s(t as u32))?,
            WasmBytecode::I64SConvertF32 => Self::trunc(Slot(x0).f32(), -9_223_373_136_366_403_584.0_f32, 9_223_372_036_854_775_808.0_f32, |t| (t as i64) as u64)?,
            WasmBytecode::I64UConvertF32 => Self::trunc(Slot(x0).f32(), -1.0_f32, 18_446_744_073_709_551_616.0_f32, |t| t as u64)?,
            WasmBytecode::I64SConvertF64 => Self::trunc(Slot(x0).f64(), -9_223_372_036_854_777_856.0_f64, 9_223_372_036_854_775_808.0_f64, |t| (t as i64) as u64)?,
            WasmBytecode::I64UConvertF64 => Self::trunc(Slot(x0).f64(), -1.0_f64, 18_446_744_073_709_551_616.0_f64, |t| t as u64)?,
            WasmBytecode::I32SConvertSatF32 => {
                let x = Slot(x0).f32();
                i32s(x as i32)
            }
            WasmBytecode::I32UConvertSatF32 => {
                let x = Slot(x0).f32();
                u32s(x as u32)
            }
            WasmBytecode::I32SConvertSatF64 => {
                let x = Slot(x0).f64();
                i32s(x as i32)
            }
            WasmBytecode::I32UConvertSatF64 => {
                let x = Slot(x0).f64();
                u32s(x as u32)
            }
            WasmBytecode::I64SConvertSatF32 => {
                let x = Slot(x0).f32();
                (x as i64) as u64
            }
            WasmBytecode::I64UConvertSatF32 => {
                let x = Slot(x0).f32();
                x as u64
            }
            WasmBytecode::I64SConvertSatF64 => {
                let x = Slot(x0).f64();
                (x as i64) as u64
            }
            WasmBytecode::I64UConvertSatF64 => {
                let x = Slot(x0).f64();
                x as u64
            }
            WasmBytecode::I64SConvertI32 => {
                let x = Slot(x0).i32();
                i64::from(x) as u64
            }
            WasmBytecode::I64UConvertI32 => {
                let x = Slot(x0).u32();
                u64::from(x)
            }
            WasmBytecode::F32SConvertI32 => {
                let x = Slot(x0).i32();
                f32s(x as f32)
            }
            WasmBytecode::F32UConvertI32 => {
                let x = Slot(x0).u32();
                f32s(x as f32)
            }
            WasmBytecode::F32SConvertI64 => {
                let x = Slot(x0).i64();
                f32s(x as f32)
            }
            WasmBytecode::F32UConvertI64 => {
                let x = Slot(x0).u64();
                f32s(x as f32)
            }
            WasmBytecode::F32ConvertF64 => {
                let x = Slot(x0).f64();
                f32s(x as f32)
            }
            WasmBytecode::F64SConvertI32 => {
                let x = Slot(x0).i32();
                f64s(f64::from(x))
            }
            WasmBytecode::F64UConvertI32 => {
                let x = Slot(x0).u32();
                f64s(f64::from(x))
            }
            WasmBytecode::F64SConvertI64 => {
                let x = Slot(x0).i64();
                f64s(x as f64)
            }
            WasmBytecode::F64UConvertI64 => {
                let x = Slot(x0).u64();
                f64s(x as f64)
            }
            WasmBytecode::F64ConvertF32 => {
                let x = Slot(x0).f32();
                f64s(f64::from(x))
            }
            WasmBytecode::I32ReinterpretF32 | WasmBytecode::F32ReinterpretI32 => {
                let x = Slot(x0).u32();
                u32s(x)
            }
            WasmBytecode::I64ReinterpretF64 | WasmBytecode::F64ReinterpretI64 => Slot(x0).u64(),
            WasmBytecode::I32SExtendI8 => {
                let x = Slot(x0).u32();
                i32s(i32::from(x as u8 as i8))
            }
            WasmBytecode::I32SExtendI16 => {
                let x = Slot(x0).u32();
                i32s(i32::from(x as u16 as i16))
            }
            WasmBytecode::I64SExtendI8 => {
                let x = Slot(x0).u64();
                i64::from(x as u8 as i8) as u64
            }
            WasmBytecode::I64SExtendI16 => {
                let x = Slot(x0).u64();
                i64::from(x as u16 as i16) as u64
            }
            WasmBytecode::I64SExtendI32 => {
                let x = Slot(x0).u64();
                i64::from(x as u32 as i32) as u64
            }
            _ => return Ok(None),
        }))
    }
}

impl Slot {
    fn i64(self) -> i64 {
        self.0.cast_signed()
    }

    fn u64(self) -> u64 {
        self.0
    }
}

struct Float;

impl Float {
    fn min32(x: f32, y: f32) -> f32 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f32::from_bits(x.to_bits() | y.to_bits())
        } else {
            x.min(y)
        }
    }

    fn max32(x: f32, y: f32) -> f32 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f32::from_bits(x.to_bits() & y.to_bits())
        } else {
            x.max(y)
        }
    }

    fn min64(x: f64, y: f64) -> f64 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f64::from_bits(x.to_bits() | y.to_bits())
        } else {
            x.min(y)
        }
    }

    fn max64(x: f64, y: f64) -> f64 {
        if x.is_nan() || y.is_nan() {
            x + y
        } else if x == y {
            f64::from_bits(x.to_bits() & y.to_bits())
        } else {
            x.max(y)
        }
    }
}
