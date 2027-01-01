//! Buffers, views on them, and mapped arguments.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Backing;
use crate::Collect;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;
use core::ptr::NonNull;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum ElementKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

impl ElementKind {
    pub const ALL: [ElementKind; 12] = [
        ElementKind::Int8,
        ElementKind::Uint8,
        ElementKind::Uint8Clamped,
        ElementKind::Int16,
        ElementKind::Uint16,
        ElementKind::Int32,
        ElementKind::Uint32,
        ElementKind::Float16,
        ElementKind::Float32,
        ElementKind::Float64,
        ElementKind::BigInt64,
        ElementKind::BigUint64,
    ];

    pub fn size(self) -> usize {
        match self {
            ElementKind::Int8 | ElementKind::Uint8 | ElementKind::Uint8Clamped => 1,
            ElementKind::Int16 | ElementKind::Uint16 | ElementKind::Float16 => 2,
            ElementKind::Int32 | ElementKind::Uint32 | ElementKind::Float32 => 4,
            ElementKind::Float64 | ElementKind::BigInt64 | ElementKind::BigUint64 => 8,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ElementKind::Int8 => "Int8Array",
            ElementKind::Uint8 => "Uint8Array",
            ElementKind::Uint8Clamped => "Uint8ClampedArray",
            ElementKind::Int16 => "Int16Array",
            ElementKind::Uint16 => "Uint16Array",
            ElementKind::Int32 => "Int32Array",
            ElementKind::Uint32 => "Uint32Array",
            ElementKind::Float16 => "Float16Array",
            ElementKind::Float32 => "Float32Array",
            ElementKind::Float64 => "Float64Array",
            ElementKind::BigInt64 => "BigInt64Array",
            ElementKind::BigUint64 => "BigUint64Array",
        }
    }

    pub fn view_name(self) -> &'static str {
        match self {
            ElementKind::Int8 => "Int8",
            ElementKind::Uint8 | ElementKind::Uint8Clamped => "Uint8",
            ElementKind::Int16 => "Int16",
            ElementKind::Uint16 => "Uint16",
            ElementKind::Int32 => "Int32",
            ElementKind::Uint32 => "Uint32",
            ElementKind::Float16 => "Float16",
            ElementKind::Float32 => "Float32",
            ElementKind::Float64 => "Float64",
            ElementKind::BigInt64 => "BigInt64",
            ElementKind::BigUint64 => "BigUint64",
        }
    }

    pub fn is_bigint(self) -> bool {
        matches!(self, ElementKind::BigInt64 | ElementKind::BigUint64)
    }
}

/// Where the bytes of a buffer are now: what a typed array looks at for an element, and machine code for the typed array.
///
/// It stays at one place as long as its buffer is there, while the bytes come and go. Of a shared memory that somebody else makes grow it tells the length of
/// before; whoever looks past that asks the buffer.
#[repr(C)]
#[derive(Debug)]
pub struct Window {
    bytes: Cell<*mut u8>,
    /// How many can be read: none of a detached buffer.
    len: Cell<usize>,
    /// How many can be written: none of an immutable buffer either.
    room: Cell<usize>,
}

impl Window {
    pub(crate) const BYTES: usize = core::mem::offset_of!(Window, bytes);
    pub(crate) const LEN: usize = core::mem::offset_of!(Window, len);
    pub(crate) const ROOM: usize = core::mem::offset_of!(Window, room);

    #[inline]
    pub(crate) fn bytes(&self) -> *mut u8 {
        self.bytes.get()
    }

    /// How many bytes can be read, or else written.
    #[inline]
    pub(crate) fn len(&self, write: bool) -> usize {
        if write { self.room.get() } else { self.len.get() }
    }
}

/// It holds as long as the buffer does.
#[derive(Clone, Copy, Debug)]
#[repr(transparent)]
pub(crate) struct WindowPtr(NonNull<Window>);

// SAFETY: only whoever has the heap looks through it, as at the buffer itself
unsafe impl Send for WindowPtr {}

// SAFETY: as above
unsafe impl Sync for WindowPtr {}

impl WindowPtr {
    /// # Safety
    /// The buffer is there.
    #[inline]
    pub(crate) unsafe fn get<'a>(self) -> &'a Window {
        // SAFETY: as of this
        unsafe { self.0.as_ref() }
    }
}

#[derive(Debug)]
struct WindowBox(WindowPtr);

impl Drop for WindowBox {
    fn drop(&mut self) {
        // SAFETY: made by `Box::leak`, and the typed arrays that look at it have gone with their buffer
        drop(unsafe { Box::from_raw(self.0.0.as_ptr()) });
    }
}

#[derive(Debug, Collect)]
#[collect(require_static)]
pub struct BufferData {
    bytes: Option<Backing>,
    pub max: Option<usize>,
    pub shared: bool,
    immutable: bool,
    wasm_memory: bool,
    charge: Option<crate::ExternalCharge>,
    window: WindowBox,
}

impl BufferData {
    fn made(mut bytes: Backing, max: Option<usize>, charge: Option<crate::ExternalCharge>) -> Self {
        let window = Window { bytes: Cell::new(bytes.as_mut_ptr()), len: Cell::new(bytes.len()), room: Cell::new(bytes.len()) };
        Self { bytes: Some(bytes), max, shared: false, immutable: false, wasm_memory: false, charge, window: WindowBox(WindowPtr(NonNull::from(Box::leak(Box::new(window))))) }
    }

    pub(crate) fn window(&self) -> WindowPtr {
        self.window.0
    }

    /// Looks where the bytes are now.
    fn look(&mut self) {
        // SAFETY: it is there as long as this is
        let window = unsafe { self.window.0.get() };
        let (at, len) = self.bytes.as_mut().map_or((NonNull::dangling().as_ptr(), 0), |b| (b.as_mut_ptr(), b.len()));
        window.bytes.set(at);
        window.len.set(len);
        window.room.set(if self.immutable { 0 } else { len });
    }

    /// A buffer owning `bytes`, counted in its heap's use by `charge` (from [`crate::Scope::charge_external`] for the length of `bytes`) until the buffer is
    /// collected or detached.
    pub fn new(bytes: Backing, max: Option<usize>, shared: bool, charge: crate::ExternalCharge) -> Self {
        Self { shared, ..Self::made(bytes, max, Some(charge)) }
    }

    pub fn new_immutable(bytes: Vec<u8>, charge: crate::ExternalCharge) -> Self {
        let mut made = Self { immutable: true, ..Self::made(bytes.into(), None, Some(charge)) };
        made.look();
        made
    }

    /// A view of a WebAssembly memory, which counts its bytes itself.
    pub fn for_wasm_memory(bytes: Backing) -> Self {
        Self { wasm_memory: true, ..Self::made(bytes, None, None) }
    }

    /// As [`BufferData::for_wasm_memory`], of one that several agents may share.
    pub fn for_shared_wasm_memory(bytes: alloc::sync::Arc<crate::SharedMemory>) -> Self {
        Self { shared: true, ..Self::for_wasm_memory(bytes.into()) }
    }

    pub fn is_detachable(&self) -> bool {
        !self.shared && !self.immutable && !self.wasm_memory
    }

    pub fn is_immutable(&self) -> bool {
        self.immutable
    }

    pub fn bytes(&self) -> Option<&Backing> {
        self.bytes.as_ref()
    }

    pub fn bytes_mut(&mut self) -> Option<&mut [u8]> {
        if self.immutable { None } else { self.bytes.as_deref_mut() }
    }

    /// As [`Backing::update`]; `None` of a detached or immutable buffer.
    pub fn update(&mut self, at: usize, size: usize, f: impl Fn(u64) -> Option<u64>) -> Option<u64> {
        if self.immutable { None } else { self.bytes.as_mut().map(|b| b.update(at, size, f)) }
    }

    /// Take the bytes out of a detachable buffer, giving back their charge: whoever adopts them charges them again.
    pub fn detach(&mut self) -> Option<Backing> {
        if !self.is_detachable() {
            return None;
        }
        self.charge = None;
        let bytes = self.bytes.take();
        self.look();
        bytes
    }

    /// As [`BufferData::detach`], keeping the charge with the bytes for a new buffer that adopts them in the same heap.
    pub fn detach_charged(&mut self) -> Option<(Backing, crate::ExternalCharge)> {
        if !self.is_detachable() || self.bytes.is_none() || self.charge.is_none() {
            return None;
        }
        let taken = (self.bytes.take()?, self.charge.take()?);
        self.look();
        Some(taken)
    }

    /// Make room to resize the bytes to `len` (see [`Backing::reserve`]).
    pub fn reserve(&mut self, len: usize) -> bool {
        let fits = !self.immutable && self.bytes.as_mut().is_some_and(|b| b.reserve(len));
        self.look();
        fits
    }

    pub fn detach_wasm_memory(&mut self) {
        if self.wasm_memory {
            self.bytes = None;
            self.look();
        }
    }

    /// Resize the bytes to `len`. `more` is the charge for the bytes it grows by (from [`crate::Scope::charge_external`], none to shrink); shrinking gives
    /// bytes back. False, and nothing changed, when the bytes cannot take that length (external bytes, a shared memory past its maximum, or no memory for
    /// more bytes).
    pub fn resize(&mut self, len: usize, more: crate::ExternalCharge) -> bool {
        let Some(bytes) = self.bytes.as_mut().filter(|_| !self.immutable) else { return false };
        let fits = bytes.resize(len);
        self.look();
        if !fits {
            return false;
        }
        if let Some(charge) = &mut self.charge {
            charge.merge(more);
            charge.release(charge.bytes().saturating_sub(len));
        }
        true
    }
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct ViewData<'scope> {
    pub buffer: JsObject<'scope>,
    pub offset: usize,
    pub length: Option<usize>,
}

#[derive(Clone, Debug, Collect)]
#[collect(no_drop)]
pub struct ArgumentsMap<'scope> {
    pub env: JsEnv<'scope>,
    pub slots: Vec<Option<u16>>,
}
