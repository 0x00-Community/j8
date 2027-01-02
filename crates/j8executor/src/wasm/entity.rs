use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use j8bytecode::{WasmGlobalType, WasmHandler, WasmMemoryType, WasmModule, WasmReferences, WasmTableType};
use j8framework::paragc::{WORD_POINTER_MIN, word_pointer};
use j8framework::{Collect, ExternalCharge, GcSlot, IsoCell, Mutation, ScopeLocal, SharedMemory, Static, WordSlot, gc_from_raw};
use j8lockfree::{AtomicRefCell, OnceBox};

use super::types::Types;
use super::{WasmTrap, quick};
use crate::jit::Compiled;

pub const OBJECT_TAG: u64 = 0xFFFE << 48;
const TAG_MASK: u64 = 0xFFFF << 48;

/// A function's code as the interpreter runs it.
pub struct Code {
    pub code: j8bytecode::Code,
    pub handlers: Box<[WasmHandler]>,
    pub references: WasmReferences,
    /// Parameter and result values; a `v128` is one value in two registers.
    pub params: u32,
    pub results: u32,
    pub registers: u32,
    /// Result words: the most a `retn` returns.
    pub outputs: u32,
    pub memory64: Option<bool>,
    /// The first memory is shared.
    pub shared: bool,
    /// `WasmStore::quick` can run it.
    pub quick: bool,
    /// Imported functions of the module.
    pub imports: u32,
    /// The module's machine entries (`WasmCompiled::entries`).
    pub entries: u64,
    /// The type of each global of the module.
    pub globals: Arc<[j8bytecode::WasmValType]>,
    /// This function's machine entry in `entries`, if it is a defined function.
    entry: Option<usize>,
    /// Its machine code for calls, and how many there were.
    pub called: Entrance,
    pub calls: AtomicU32,
    /// Its machine code for going on in one of its loops, and how many rounds these made.
    pub looped: Entrance,
    pub loops: AtomicU32,
}

/// Where machine code begins, once it is known whether there is any.
#[derive(Default)]
pub struct Entrance(AtomicU64);

impl Entrance {
    /// No code begins at an odd address.
    const NEVER: u64 = 1;

    #[inline]
    pub fn get(&self) -> Compiled<u64> {
        match self.0.load(Ordering::Acquire) {
            0 => Compiled::Later,
            Self::NEVER => Compiled::Never,
            at => Compiled::Ready(at),
        }
    }

    /// What is known from now on: `made`, unless another isolate was first, as modules are shared.
    pub fn settle(&self, made: &Compiled<u64>) -> Compiled<u64> {
        let to = match *made {
            Compiled::Later => return self.get(),
            Compiled::Never => Self::NEVER,
            Compiled::Ready(at) => at,
        };
        // Either it is there now, or it was
        let _ = self.0.compare_exchange(0, to, Ordering::AcqRel, Ordering::Acquire);
        self.get()
    }
}

impl Code {
    fn new(f: &j8bytecode::WasmFunction, memory: Option<WasmMemoryType>, imports: u32, entries: &[AtomicU64], globals: &Arc<[j8bytecode::WasmValType]>, index: Option<usize>) -> Self {
        let outputs = f.code.insns.iter().filter(|w| w.op() == Some(j8bytecode::Op::ReturnN)).map(|w| u32::from(w.b())).max().unwrap_or(0);
        Self {
            code: f.code.clone(),
            handlers: f.handlers.clone(),
            references: f.references.clone(),
            params: f.params,
            results: f.results,
            registers: u32::from(f.code.registers),
            outputs,
            memory64: memory.map(|m| m.memory64),
            shared: memory.is_some_and(|m| m.shared),
            quick: quick::runs(&f.code.insns, usize::from(f.code.registers)),
            imports,
            entries: entries.as_ptr() as usize as u64,
            globals: Arc::clone(globals),
            entry: index.filter(|&i| i < entries.len()).map(|i| core::ptr::from_ref(&entries[i]) as usize),
            called: Entrance::default(),
            calls: AtomicU32::new(0),
            looped: Entrance::default(),
            loops: AtomicU32::new(0),
        }
    }

    /// How many words the frame of its machine code has for registers, before a `Held`.
    pub fn filed(&self) -> usize {
        (self.registers as usize).max(self.code.params.into()) + 2
    }

    /// The word holding this function's machine entry, which calls from machine code read.
    pub fn entry(&self) -> Option<&AtomicU64> {
        // SAFETY: the cell is in the module's `entries`, which outlive every `Code` the module made.
        self.entry.map(|a| unsafe { &*(a as *const AtomicU64) })
    }
}

/// What an object keeps outside the heap, counted in its use, when that is much. Fewer bytes are not: a charge costs more than making the object, and the heap
/// counts the rest of it, which is about as large.
#[derive(Default)]
pub struct Held(#[expect(dead_code, reason = "gives the bytes back when it is dropped")] Option<ExternalCharge>);

impl Held {
    const LEAST: usize = 128;

    pub fn new(mc: &Mutation<'_>, bytes: usize) -> Self {
        Self((bytes >= Self::LEAST).then(|| mc.gc_scope().charge_held(bytes)))
    }
}

pub struct WasmCompiled {
    pub module: Arc<WasmModule>,
    code: Box<[OnceBox<Arc<Code>>]>,
    inits: Box<[OnceBox<Arc<Code>>]>,
    /// The machine entry of each function, imported ones first as the module numbers them: zero until it has one, and for those always.
    entries: Box<[AtomicU64]>,
    imports: u32,
    /// The type of each global, imported ones first.
    globals: Arc<[j8bytecode::WasmValType]>,
    /// For the module. Every heap it is in counts it whole, beside its objects as a buffer's bytes are: it is made once, and large whatever the script then keeps.
    #[expect(dead_code, reason = "gives the bytes back when it is dropped")]
    charge: Option<ExternalCharge>,
}

impl From<WasmModule> for WasmCompiled {
    fn from(module: WasmModule) -> Self {
        Self::from(Arc::new(module))
    }
}

/// The bytecode is shared. What is made from it when it runs is not: machine code belongs to the tier that made it.
impl From<Arc<WasmModule>> for WasmCompiled {
    fn from(module: Arc<WasmModule>) -> Self {
        let code = module.functions.iter().map(|_| OnceBox::default()).collect();
        let inits = module.inits.iter().map(|_| OnceBox::default()).collect();
        let entries = module.functions.iter().map(|_| AtomicU64::new(0)).collect();
        let imports = u32::try_from(module.imports.iter().filter(|i| matches!(i.kind, j8bytecode::WasmImportKind::Func(_))).count()).unwrap_or(u32::MAX);
        let imported = module.imports.iter().filter_map(|i| if let j8bytecode::WasmImportKind::Global(g) = &i.kind { Some(g.content) } else { None });
        let globals = imported.chain(module.globals.iter().map(|g| g.ty.content)).collect();
        Self { module, code, inits, entries, imports, globals, charge: None }
    }
}

impl WasmCompiled {
    /// The module, which `charge` counts for as long as this lives.
    #[must_use]
    pub(super) fn counted(self, charge: ExternalCharge) -> Self {
        Self { charge: Some(charge), ..self }
    }

    /// The type of memory 0.
    fn memory(&self) -> Option<WasmMemoryType> {
        let imported = self.module.imports.iter().find_map(|i| if let j8bytecode::WasmImportKind::Memory(m) = i.kind { Some(m) } else { None });
        imported.or_else(|| self.module.memories.first().copied())
    }

    /// The code of function `index` when it is one of the module's own that was called before.
    pub fn defined(&self, index: u32) -> Option<&Arc<Code>> {
        if index < self.imports { None } else { self.code.get(index as usize)?.get() }
    }

    pub fn code(&self, index: u32) -> Arc<Code> {
        self.code[index as usize].get_or_init(|| Arc::new(Code::new(&self.module.functions[index as usize], self.memory(), self.imports, &self.entries, &self.globals, Some(index as usize)))).clone()
    }

    pub fn init(&self, index: u32) -> Arc<Code> {
        self.inits[index as usize].get_or_init(|| Arc::new(Code::new(&self.module.inits[index as usize], self.memory(), self.imports, &self.entries, &self.globals, None))).clone()
    }
}

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmTypes(pub Static<AtomicRefCell<Types>>);

#[derive(Collect)]
#[collect(no_drop)]
pub struct WasmCells<'scope>(pub Box<[WordSlot<'scope>]>, Static<Held>);

impl<'scope> WasmCells<'scope> {
    /// `n` cells for `words`. None when `has_room` refuses their bytes, or the system.
    pub fn alloc(mc: &Mutation<'scope>, n: usize, words: impl IntoIterator<Item = u64>, has_room: impl FnOnce(usize) -> bool) -> Option<ScopeLocal<'scope, Self>> {
        let bytes = n.checked_mul(size_of::<WordSlot<'scope>>())?;
        if bytes >= Self::ASKED_FROM && !has_room(bytes) {
            return None;
        }
        let mut cells = Vec::new();
        cells.try_reserve_exact(n).ok()?;
        cells.extend(words.into_iter().map(WordSlot::new));
        Some(mc.alloc(Self(cells.into(), Static(Held::new(mc, bytes)))))
    }

    /// Fewer bytes are not worth asking for: the heap's limit sees them soon enough.
    const ASKED_FROM: usize = 4096;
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

    /// Makes it `len` long, which it was not yet; the new cells hold `init`. False when `has_room` or the system refuses them.
    pub(super) fn grow(&self, mc: &Mutation<'scope>, len: usize, most: usize, init: u64, has_room: impl Fn(usize) -> bool) -> bool {
        let old = self.cells();
        let room: &[WordSlot<'scope>] = self.cells.get().map_or(&[], |c| &c.get().0);
        if let Some(fresh) = room.get(old.len()..len) {
            for cell in fresh {
                cell.set(mc.gc_scope(), init);
            }
        } else {
            let words = |room: usize| old.iter().map(WordSlot::get).chain(core::iter::repeat_n(init, len - old.len())).chain(core::iter::repeat_n(0, room - len));
            let roomy = len.max(old.len() + old.len() / 2).min(most.max(len));
            let larger = WasmCells::alloc(mc, roomy, words(roomy), &has_room).or_else(|| WasmCells::alloc(mc, len, words(len), &has_room));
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

/// A linear memory's bytes, counted in its heap's use by `charge` for as long as they live (buffer views share them). Those that several agents may share never
/// move; each heap they are in counts them.
pub struct Bytes {
    shared: Option<Arc<SharedMemory>>,
    data: UnsafeCell<Vec<u8>>,
    charge: UnsafeCell<ExternalCharge>,
}

unsafe impl Send for Bytes {}

unsafe impl Sync for Bytes {}

impl Bytes {
    #[expect(clippy::mut_from_ref, reason = "linear memory belongs to its isolate's single thread, like IsoCell; no two slices are held at once")]
    pub fn slice(&self) -> &mut [u8] {
        match &self.shared {
            Some(shared) => unsafe { core::slice::from_raw_parts_mut(shared.as_ptr(), shared.len()) },
            None => unsafe { &mut *self.data.get() },
        }
    }

    /// The bytes there are now of a shared memory, which these keep.
    pub fn window(self: &Arc<Self>) -> Option<Arc<SharedMemory>> {
        // SAFETY: `self` has the memory.
        self.shared.as_ref().map(|shared| unsafe { shared.window(Arc::<Self>::clone(self)) })
    }

    /// Makes a shared memory longer by the bytes `more` counts: how long it was, or None when it cannot be that long.
    pub fn grow_shared(&self, more: ExternalCharge) -> Option<usize> {
        let before = self.shared.as_ref()?.grow_by(more.bytes())?;
        unsafe { &mut *self.charge.get() }.merge(more);
        Some(before)
    }

    /// `n` zeros the system has not backed with memory yet where it can do that: a guest may ask for gigabytes and touch a page. None when it refuses.
    fn zeroed(n: usize) -> Option<Vec<u8>> {
        if n == 0 {
            return Some(Vec::new());
        }
        let p = unsafe { alloc::alloc::alloc_zeroed(core::alloc::Layout::array::<u8>(n).ok()?) };
        (!p.is_null()).then(|| unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(p, n)) }.into_vec())
    }

    /// Grow to `len` bytes, counting the new ones with `more`. False, and nothing changed, when there is no memory for them.
    pub fn grow(&self, len: usize, more: ExternalCharge) -> bool {
        let data = unsafe { &mut *self.data.get() };
        // Mostly new bytes: better copy the old ones than write zeros over the rest
        if len / 2 > data.len() {
            let Some(mut grown) = Self::zeroed(len) else { return false };
            grown[..data.len()].copy_from_slice(data);
            *data = grown;
        } else {
            if len > data.len() && data.try_reserve_exact(len - data.len()).is_err() {
                return false;
            }
            data.resize(len, 0);
        }
        unsafe { &mut *self.charge.get() }.merge(more);
        true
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

impl WasmMemory<'_> {
    /// The most pages a memory of type `ty` can have, whatever its own maximum: as the JavaScript interface has it, 4 GiB with 32-bit addresses and 16 GiB with 64-bit ones.
    pub fn most_pages(ty: WasmMemoryType) -> u64 {
        match (ty.page_size_log2, ty.memory64) {
            (16, false) => 65_536,
            (16, true) => 262_144,
            _ => u32::MAX.into(),
        }
    }

    /// As [`WasmMemory::most_pages`], with its own maximum.
    pub fn most_pages_of(ty: WasmMemoryType) -> u64 {
        ty.limits.max.unwrap_or(u64::MAX).min(Self::most_pages(ty))
    }

    /// The bytes a memory of type `ty` starts with (None for more than it can have).
    pub fn initial_bytes(ty: WasmMemoryType) -> Option<usize> {
        if ty.limits.min > Self::most_pages(ty) {
            return None;
        }
        usize::try_from(ty.limits.min.checked_mul(1 << ty.page_size_log2)?).ok()
    }

    /// A memory of type `ty`, its bytes counted by `charge` (for [`WasmMemory::initial_bytes`]); None when there is no memory for them. `share` makes those of
    /// a shared one, from how many they are and how many they may become.
    pub fn new(ty: WasmMemoryType, charge: ExternalCharge, share: impl FnOnce(usize, usize) -> Option<Arc<SharedMemory>>) -> Option<Self> {
        let len = Self::initial_bytes(ty)?;
        if ty.shared {
            let most = usize::try_from(Self::most_pages_of(ty).checked_mul(1 << ty.page_size_log2)?).ok()?;
            return Some(Self::sharing(ty, share(len, most)?, charge));
        }
        Some(Self::with_bytes(ty, Bytes { shared: None, data: UnsafeCell::new(Bytes::zeroed(len)?), charge: UnsafeCell::new(charge) }))
    }

    /// A memory of this agent's over bytes that others have too, counted here by `charge`.
    pub fn sharing(ty: WasmMemoryType, memory: Arc<SharedMemory>, charge: ExternalCharge) -> Self {
        Self::with_bytes(ty, Bytes { shared: Some(memory), data: UnsafeCell::default(), charge: UnsafeCell::new(charge) })
    }

    fn with_bytes(ty: WasmMemoryType, bytes: Bytes) -> Self {
        Self { ty: Static(ty), bytes: Static(Arc::new(bytes)), buffer: WordSlot::new(0), js: WordSlot::new(0) }
    }

    pub fn shared(&self) -> Option<&Arc<SharedMemory>> {
        self.bytes.shared.as_ref()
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

    pub fn address(&self, addr: u64, offset: u64, size: usize) -> Result<usize, WasmTrap> {
        let ea = u128::from(self.index(addr)) + u128::from(offset);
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
    pub(super) places: Static<Places>,
    /// For the lists of all these.
    pub(super) held: Static<Held>,
}

/// The address of each global's word, for machine code: 0 for a reference or a `v128`. The collector may move globals, so these are good until the next
/// collection.
pub(super) struct Places {
    /// The heap's generation they were looked up in, `NEVER` before.
    generation: IsoCell<u64>,
    at: Box<[IsoCell<u64>]>,
}

impl Places {
    const NEVER: u64 = u64::MAX;

    pub(super) fn new(globals: usize) -> Self {
        Self { generation: IsoCell::new(Self::NEVER), at: (0..globals).map(|_| IsoCell::new(0)).collect() }
    }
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

    /// Where machine code finds the address of each global's word, in generation `now` of the heap.
    pub(super) fn places(&self, now: u64) -> *const IsoCell<u64> {
        let places = &self.places;
        if places.generation.get() != now {
            for (at, g) in places.at.iter().zip(&self.globals) {
                at.set(match g.get().map(ScopeLocal::get) {
                    Some(g) if !g.is_ref() && g.ty.content != j8bytecode::WasmValType::V128 => g.value.as_ptr() as usize as u64,
                    _ => 0,
                });
            }
            // While it is being instantiated some are not there yet
            if self.globals.iter().all(|g| g.get().is_some()) {
                places.generation.set(now);
            }
        }
        places.at.as_ptr()
    }

    pub fn ty(&self, i: impl TryInto<usize>) -> u32 {
        self.types[i.try_into().unwrap_or(usize::MAX)]
    }
}

pub struct Ptr;

impl Ptr {
    pub fn of<T>(p: ScopeLocal<'_, T>) -> u64 {
        OBJECT_TAG | u64::try_from(p.as_ptr().expose_provenance()).unwrap_or(0)
    }

    /// As [`Ptr::of`] for what a handle of the heap gave.
    pub fn at<T>(p: &T) -> u64 {
        OBJECT_TAG | u64::try_from(core::ptr::from_ref(p).expose_provenance()).unwrap_or(0)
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
