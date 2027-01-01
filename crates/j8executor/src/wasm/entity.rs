use alloc::alloc::{Layout, alloc_zeroed};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use j8bytecode::{Decoded, Decoder, OperandValue, WasmBytecode, WasmGlobalType, WasmHandler, WasmMemoryType, WasmModule, WasmReferences, WasmTableType};
use j8framework::paragc::{WORD_POINTER_MIN, word_pointer};
use j8framework::{Charge, Collect, GcSlot, IsoCell, Limits, Mutation, ScopeLocal, Static, WordSlot, gc_from_raw};
use j8lockfree::{AtomicRefCell, OnceBox};

use super::types::Types;
use super::{WasmMachine, WasmTrap};

pub const OBJECT_TAG: u64 = 0xFFFE << 48;
const TAG_MASK: u64 = 0xFFFF << 48;

pub struct Code {
    pub ops: Vec<Decoded<WasmBytecode>>,
    pub at: Vec<u32>,
    pub bits: Box<[u64]>,
    pub tables: Box<[Box<[u32]>]>,
    pub handlers: Box<[WasmHandler]>,
    pub params: u32,
    pub results: u32,
    pub registers: u32,
    pub vector: bool,
    pub references: WasmReferences,
    pub memory64: Option<bool>,
    pub jit: OnceBox<WasmMachine>,
    pub calls: AtomicU32,
    pub loops: AtomicU32,
    pub imports: u32,
    pub entries: usize,
    entry: usize,
}

impl Code {
    pub fn entry(&self) -> Option<&AtomicU64> {
        (self.entry != 0).then(|| unsafe { &*(self.entry as *const AtomicU64) })
    }

    pub fn target(&self, d: &Decoded<WasmBytecode>, rel: OperandValue) -> usize {
        let byte = usize::try_from(OperandValue::try_from(d.offset).unwrap_or(0) + rel).unwrap_or(0);
        self.at.get(byte).map_or(usize::MAX, |&i| i as usize)
    }
}

impl Code {
    fn new(f: &j8bytecode::WasmFunction, memory64: Option<bool>, imports: u32, entries: &[AtomicU64], index: Option<usize>) -> Self {
        let ops: Vec<Decoded<WasmBytecode>> = Decoder::<WasmBytecode>::from(&f.code[..]).map_while(Result::ok).collect();
        let mut at = alloc::vec![u32::MAX; f.code.len() + 1];
        for (i, d) in ops.iter().enumerate() {
            at[d.offset] = u32::try_from(i).unwrap_or(u32::MAX);
        }
        Self {
            ops,
            at,
            bits: f.bits.clone(),
            tables: f.tables.clone(),
            handlers: f.handlers.clone(),
            params: f.params,
            results: f.results,
            registers: f.registers,
            vector: f.vector,
            references: f.references.clone(),
            memory64,
            jit: OnceBox::default(),
            calls: AtomicU32::new(0),
            loops: AtomicU32::new(0),
            imports,
            entries: entries.as_ptr() as usize,
            entry: index.and_then(|i| entries.get(i)).map_or(0, |c| core::ptr::from_ref(c) as usize),
        }
    }
}

pub struct WasmCompiled {
    pub module: Arc<WasmModule>,
    code: Box<[OnceBox<Arc<Code>>]>,
    inits: Box<[OnceBox<Arc<Code>>]>,
    entries: Box<[AtomicU64]>,
    imports: u32,
    #[expect(dead_code, reason = "only dropped along with the module")]
    charge: Option<Charge>,
}

impl From<WasmModule> for WasmCompiled {
    fn from(module: WasmModule) -> Self {
        Self::from(Arc::new(module))
    }
}

/// The bytecode is shared. What is made from it when it runs is not: machine code belongs to the tier that made it.
impl From<Arc<WasmModule>> for WasmCompiled {
    fn from(module: Arc<WasmModule>) -> Self {
        Self::counted(module, None)
    }
}

impl WasmCompiled {
    /// The module in memory that `charge` counts, beside the heap as a buffer's bytes are: it is made once, and large whatever the script then keeps.
    pub(super) fn counted(module: Arc<WasmModule>, charge: Option<Charge>) -> Self {
        let code = module.functions.iter().map(|_| OnceBox::default()).collect();
        let inits = module.inits.iter().map(|_| OnceBox::default()).collect();
        let entries = module.functions.iter().map(|_| AtomicU64::new(0)).collect();
        let imports = u32::try_from(module.imports.iter().filter(|i| matches!(i.kind, j8bytecode::WasmImportKind::Func(_))).count()).unwrap_or(u32::MAX);
        Self { module, code, inits, entries, imports, charge }
    }

    fn memory64(&self) -> Option<bool> {
        let imported = self.module.imports.iter().find_map(|i| if let j8bytecode::WasmImportKind::Memory(m) = i.kind { Some(m) } else { None });
        imported.or_else(|| self.module.memories.first().copied()).map(|m| m.memory64)
    }

    pub fn code(&self, index: u32) -> Arc<Code> {
        self.code[index as usize].get_or_init(|| Arc::new(Code::new(&self.module.functions[index as usize], self.memory64(), self.imports, &self.entries, Some(index as usize)))).clone()
    }

    pub fn init(&self, index: u32) -> Arc<Code> {
        self.inits[index as usize].get_or_init(|| Arc::new(Code::new(&self.module.inits[index as usize], self.memory64(), self.imports, &[], None))).clone()
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmTypes(pub Static<AtomicRefCell<Types>>);

/// What an object keeps outside the heap, when that is much.
pub struct Held(pub Option<Charge>);

impl Held {
    /// Fewer bytes are not counted: a charge costs more than making the object, and the heap counts the rest of it, which is as large.
    const LEAST: usize = 128;

    /// None when `limits` has no room for them.
    pub fn of(mc: &Mutation<'_>, limits: Option<&Limits<'_>>, bytes: usize) -> Option<Self> {
        match limits {
            Some(limits) if bytes >= Self::LEAST => limits.hold(mc, bytes).map(|charge| Self(Some(charge))),
            _ => Some(Self(None)),
        }
    }

    pub fn few(mc: &Mutation<'_>, limits: Option<&Limits<'_>>, bytes: usize) -> Self {
        Self(limits.filter(|_| bytes >= Self::LEAST).map(|limits| limits.hold_few(mc, bytes)))
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmCells<'scope>(pub Box<[WordSlot<'scope>]>, Static<Option<Charge>>);

impl<'scope> WasmCells<'scope> {
    pub fn alloc(mc: &Mutation<'scope>, words: impl IntoIterator<Item = u64>) -> ScopeLocal<'scope, Self> {
        mc.alloc(Self(words.into_iter().map(WordSlot::new).collect(), Static(None)))
    }

    /// As [`WasmCells::alloc`] for `n` cells, counted in the heap. None when `limits` or the system has no room for them.
    pub fn try_alloc(mc: &Mutation<'scope>, limits: Option<&Limits<'_>>, n: usize, words: impl IntoIterator<Item = u64>) -> Option<ScopeLocal<'scope, Self>> {
        let charge = Held::of(mc, limits, n.checked_mul(size_of::<WordSlot<'scope>>())?)?;
        let mut cells = Vec::new();
        cells.try_reserve_exact(n).ok()?;
        cells.extend(words.into_iter().map(WordSlot::new));
        Some(mc.alloc(Self(cells.into(), Static(charge.0))))
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmFunc<'scope> {
    pub canon: u32,
    pub index: u32,
    pub instance: GcSlot<'scope, WasmInstance<'scope>>,
    pub host: WordSlot<'scope>,
    pub js: WordSlot<'scope>,
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmTable<'scope> {
    pub ty: Static<WasmTableType>,
    /// As many as the table is long, and room to grow into: a module that adds its functions one by one would copy it each time.
    cells: GcSlot<'scope, WasmCells<'scope>>,
    len: Static<AtomicUsize>,
    pub js: WordSlot<'scope>,
}

impl<'scope> WasmTable<'scope> {
    pub fn new(ty: WasmTableType, cells: ScopeLocal<'scope, WasmCells<'scope>>) -> Self {
        Self { ty: Static(ty), len: Static(AtomicUsize::new(cells.get().0.len())), cells: GcSlot::from(cells), js: WordSlot::new(0) }
    }

    pub fn cells(&self) -> &'scope [WordSlot<'scope>] {
        self.cells.get().and_then(|c| c.get().0.get(..self.len.0.load(Ordering::Relaxed))).unwrap_or(&[])
    }

    /// Makes it `len` long, which it was not yet; the new cells hold `init`. False when `limits` or the system has no room for them.
    pub(super) fn grow(&self, mc: &Mutation<'scope>, limits: Option<&Limits<'_>>, len: usize, most: usize, init: u64) -> bool {
        let old = self.cells();
        let room: &[WordSlot<'scope>] = self.cells.get().map_or(&[], |c| &c.get().0);
        if let Some(fresh) = room.get(old.len()..len) {
            for cell in fresh {
                cell.set(mc.gc_scope(), init);
            }
        } else {
            let words = |room: usize| old.iter().map(WordSlot::get).chain(core::iter::repeat_n(init, len - old.len())).chain(core::iter::repeat_n(0, room - len));
            let roomy = len.max(old.len() + old.len() / 2).min(most.max(len));
            let larger = WasmCells::try_alloc(mc, limits, roomy, words(roomy)).or_else(|| WasmCells::try_alloc(mc, limits, len, words(len)));
            let Some(cells) = larger else { return false };
            self.cells.set(mc.gc_scope(), Some(cells));
        }
        self.len.0.store(len, Ordering::Relaxed);
        true
    }

    pub fn index(&self, v: u64) -> u64 {
        if self.ty.table64 { v } else { v & u64::from(u32::MAX) }
    }
}

pub struct Bytes {
    data: UnsafeCell<Vec<u8>>,
    charge: UnsafeCell<Option<Charge>>,
}

unsafe impl Send for Bytes {}

unsafe impl Sync for Bytes {}

impl Bytes {
    fn zeroed(len: usize, charge: Option<Charge>) -> Option<Self> {
        let data = if len == 0 {
            Vec::new()
        } else {
            let layout = Layout::array::<u8>(len).ok()?;
            let ptr = unsafe { alloc_zeroed(layout) };
            if ptr.is_null() {
                return None;
            }
            unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, len)) }.into_vec()
        };
        Some(Self { data: UnsafeCell::new(data), charge: UnsafeCell::new(charge) })
    }

    #[expect(clippy::mut_from_ref, reason = "linear memory belongs to its isolate's single thread, like IsoCell; no two slices are held at once")]
    pub fn slice(&self) -> &mut [u8] {
        unsafe { &mut *self.data.get() }
    }

    #[expect(clippy::mut_from_ref, reason = "the charge follows the linear memory it counts, on the same single thread")]
    fn charge(&self) -> &mut Option<Charge> {
        unsafe { &mut *self.charge.get() }
    }

    fn reserve(&self, len: usize) -> bool {
        let data = unsafe { &mut *self.data.get() };
        if data.try_reserve_exact(len.saturating_sub(data.len())).is_err() {
            return false;
        }
        data.resize(len, 0);
        true
    }

    #[must_use]
    pub fn resize(&self, len: usize) -> bool {
        if !self.reserve(len) {
            return false;
        }
        if let Some(charge) = self.charge() {
            charge.resize(len);
        }
        true
    }

    #[must_use]
    pub fn resize_within(&self, len: usize, mc: &Mutation<'_>, limits: &Limits<'_>) -> bool {
        let slot = self.charge();
        let before = slot.as_ref().map(Charge::bytes);
        let charged = match slot {
            Some(charge) => limits.grow(charge, mc, len),
            None => limits.charge(mc, len).map(|charge| *slot = Some(charge)).is_some(),
        };
        if !charged {
            return false;
        }
        if self.reserve(len) {
            return true;
        }
        match (slot, before) {
            (Some(charge), Some(bytes)) => charge.resize(bytes),
            (slot, _) => *slot = None,
        }
        false
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmMemory<'scope> {
    pub ty: Static<WasmMemoryType>,
    pub bytes: Static<Arc<Bytes>>,
    pub buffer: WordSlot<'scope>,
    pub js: WordSlot<'scope>,
}

pub const MAX_MEMORY64_BYTES: u64 = 1 << 34;

const MAX_MEMORY32_PAGES: u64 = 65_536;

impl WasmMemory<'_> {
    pub fn max_pages(ty: &WasmMemoryType) -> u64 {
        let spec = ty.limits.max.unwrap_or(u64::MAX);
        let limit = if ty.memory64 {
            MAX_MEMORY64_BYTES >> ty.page_size_log2
        } else if ty.page_size_log2 == 16 {
            MAX_MEMORY32_PAGES
        } else {
            u64::from(u32::MAX)
        };
        spec.min(limit)
    }

    pub fn byte_len(ty: &WasmMemoryType, pages: u64) -> Option<usize> {
        if pages > Self::max_pages(ty) {
            return None;
        }
        usize::try_from(pages << ty.page_size_log2).ok()
    }

    pub fn try_new(ty: WasmMemoryType) -> Option<Self> {
        let bytes = Bytes::zeroed(Self::byte_len(&ty, ty.limits.min)?, None)?;
        Some(Self::with_bytes(ty, bytes))
    }

    pub fn try_new_within(ty: WasmMemoryType, mc: &Mutation<'_>, limits: &Limits<'_>) -> Option<Self> {
        let len = Self::byte_len(&ty, ty.limits.min)?;
        let bytes = Bytes::zeroed(len, Some(limits.charge(mc, len)?))?;
        Some(Self::with_bytes(ty, bytes))
    }

    fn with_bytes(ty: WasmMemoryType, bytes: Bytes) -> Self {
        Self { ty: Static(ty), bytes: Static(Arc::new(bytes)), buffer: WordSlot::new(0), js: WordSlot::new(0) }
    }

    pub fn new(ty: WasmMemoryType) -> Self {
        Self::try_new(ty).unwrap_or_else(|| {
            let len = usize::try_from(ty.limits.min.saturating_mul(1 << ty.page_size_log2)).unwrap_or(usize::MAX);
            alloc::alloc::handle_alloc_error(Layout::array::<u8>(len).unwrap_or(Layout::new::<u8>()))
        })
    }

    pub fn data(&self) -> &mut [u8] {
        self.bytes.slice()
    }

    pub fn index(&self, v: u64) -> u64 {
        if self.ty.memory64 { v } else { v & u64::from(u32::MAX) }
    }

    pub fn pages(&self) -> u64 {
        u64::try_from(self.data().len()).unwrap_or(0) >> self.ty.page_size_log2
    }

    pub fn address(&self, addr: u64, offset: OperandValue, size: usize) -> Result<usize, WasmTrap> {
        let ea = u128::from(self.index(addr)) + u128::try_from(offset).unwrap_or(0);
        if ea + size as u128 > self.data().len() as u128 {
            return Err(WasmTrap::OutOfBoundsMemory);
        }
        usize::try_from(ea).map_err(|_| WasmTrap::OutOfBoundsMemory)
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmGlobal<'scope> {
    pub ty: Static<WasmGlobalType>,
    pub value: IsoCell<u64>,
    pub high: IsoCell<u64>,
    pub cell: WordSlot<'scope>,
    pub js: WordSlot<'scope>,
}

impl<'scope> WasmGlobal<'scope> {
    pub fn new(ty: WasmGlobalType, v: (u64, u128)) -> Self {
        let mut g = Self { ty: Static(ty), value: IsoCell::new(0), high: IsoCell::new(0), cell: WordSlot::new(0), js: WordSlot::new(0) };
        if g.is_ref() {
            g.cell.set_mut(v.0);
        } else {
            g.store(v);
        }
        g
    }

    fn store(&self, (s, v): (u64, u128)) {
        if self.ty.content == j8bytecode::WasmValType::V128 {
            self.value.set(u64::try_from(v & u128::from(u64::MAX)).unwrap_or(0));
            self.high.set(u64::try_from(v >> u64::BITS).unwrap_or(0));
        } else {
            self.value.set(s);
        }
    }

    fn is_ref(&self) -> bool {
        matches!(self.ty.content, j8bytecode::WasmValType::Ref(_))
    }

    pub fn get(&self) -> (u64, u128) {
        if self.is_ref() {
            (self.cell.get(), 0)
        } else if self.ty.content == j8bytecode::WasmValType::V128 {
            let lo = self.value.get();
            (lo, u128::from(lo) | (u128::from(self.high.get()) << u64::BITS))
        } else {
            (self.value.get(), 0)
        }
    }

    pub fn set(&self, mc: &Mutation<'scope>, (s, v): (u64, u128)) {
        if self.is_ref() {
            self.cell.set(mc.gc_scope(), s);
        } else {
            self.store((s, v));
        }
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmTag<'scope> {
    pub canon: u32,
    pub js: WordSlot<'scope>,
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmInstance<'scope> {
    pub module: Static<Arc<WasmCompiled>>,
    pub types: Static<Box<[u32]>>,
    pub funcs: Box<[GcSlot<'scope, WasmFunc<'scope>>]>,
    pub tables: Box<[GcSlot<'scope, WasmTable<'scope>>]>,
    pub memories: Box<[GcSlot<'scope, WasmMemory<'scope>>]>,
    pub globals: Box<[GcSlot<'scope, WasmGlobal<'scope>>]>,
    pub tags: Box<[GcSlot<'scope, WasmTag<'scope>>]>,
    pub elems: Box<[GcSlot<'scope, WasmCells<'scope>>]>,
    pub data: Box<[IsoCell<bool>]>,
    pub js: WordSlot<'scope>,
    /// for the lists of all these
    pub(super) held: Static<Option<Charge>>,
}

macro_rules! entity {
    ($($name:ident: $field:ident -> $ty:ident;)*) => {
        impl<'scope> WasmInstance<'scope> {
            $(
                pub fn $name(&self, i: impl TryInto<usize>) -> &'scope $ty<'scope> {
                    let i = i.try_into().unwrap_or(usize::MAX);
                    self.$field[i].get().unwrap_or_else(|| unreachable!("{} {i} is set during instantiation", stringify!($name))).get()
                }
            )*
        }
    };
}

entity! {
    func: funcs -> WasmFunc;
    table: tables -> WasmTable;
    memory: memories -> WasmMemory;
    global: globals -> WasmGlobal;
    tag: tags -> WasmTag;
}

impl<'scope> WasmInstance<'scope> {
    pub fn elem(&self, i: impl TryInto<usize>) -> &'scope [WordSlot<'scope>] {
        let i = i.try_into().unwrap_or(usize::MAX);
        self.elems[i].get().map_or(&[], |c| &c.get().0)
    }

    pub fn data(&self, i: impl TryInto<usize>) -> &[u8] {
        let i = i.try_into().unwrap_or(usize::MAX);
        if self.data[i].get() { &[] } else { &self.module.module.data[i].bytes }
    }

    pub fn ty(&self, i: impl TryInto<usize>) -> u32 {
        self.types[i.try_into().unwrap_or(usize::MAX)]
    }
}

pub struct Ptr;

impl Ptr {
    /// As [`Ptr::of`] for what a handle of the heap gave.
    pub fn at<T>(p: &T) -> u64 {
        OBJECT_TAG | u64::try_from(core::ptr::from_ref(p).expose_provenance()).unwrap_or(0)
    }

    pub fn of<T>(p: ScopeLocal<'_, T>) -> u64 {
        OBJECT_TAG | u64::try_from(p.as_ptr().expose_provenance()).unwrap_or(0)
    }

    pub fn is_wasm(w: u64) -> bool {
        w >= WORD_POINTER_MIN && w & TAG_MASK == OBJECT_TAG
    }

    pub fn get<'scope, T>(w: u64) -> Option<&'scope T> {
        if !Self::is_wasm(w) {
            return None;
        }
        word_pointer(w).map(|p| unsafe { gc_from_raw::<T>(p.cast()) }.get())
    }

    pub fn local<'scope, T>(w: u64) -> Option<ScopeLocal<'scope, T>> {
        if !Self::is_wasm(w) {
            return None;
        }
        word_pointer(w).map(|p| unsafe { gc_from_raw::<T>(p.cast()) })
    }
}

j8framework::paragc::brand!(pub CellsBrand = for<'heap, 'scope> WasmCells<'scope>);
j8framework::paragc::brand!(pub TypesBrand = for<'heap, 'scope> WasmTypes);
j8framework::paragc::brand!(pub InstanceBrand = for<'heap, 'scope> WasmInstance<'scope>);
j8framework::paragc::brand!(pub FuncBrand = for<'heap, 'scope> WasmFunc<'scope>);
j8framework::paragc::brand!(pub TableBrand = for<'heap, 'scope> WasmTable<'scope>);
j8framework::paragc::brand!(pub MemoryBrand = for<'heap, 'scope> WasmMemory<'scope>);
j8framework::paragc::brand!(pub GlobalBrand = for<'heap, 'scope> WasmGlobal<'scope>);
j8framework::paragc::brand!(pub TagBrand = for<'heap, 'scope> WasmTag<'scope>);
