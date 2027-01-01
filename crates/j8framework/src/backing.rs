use alloc::alloc::{Layout, alloc_zeroed, dealloc};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;
use std::sync::{Mutex, OnceLock};

pub(crate) mod wait_async;
pub(crate) mod waiters;
pub use waiters::WaitResult;

use crate::{Error, Termination};

const SHARED_ALIGN: usize = 16;

const LEAST_MAPPED: usize = 1 << 20;

pub enum Backing {
    Owned(Vec<u8>),
    External(External),
    Shared(Arc<SharedMemory>),
}

impl Backing {
    pub fn len(&self) -> usize {
        match self {
            Self::Owned(v) => v.len(),
            Self::External(e) => e.len,
            Self::Shared(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn resize(&mut self, len: usize) -> bool {
        match self {
            Self::Owned(v) => {
                if v.try_reserve_exact(len.saturating_sub(v.len())).is_err() {
                    return false;
                }
                v.resize(len, 0);
                // the bytes given up are not counted any more, so they must be gone
                v.shrink_to_fit();
                true
            }
            Self::External(e) => e.len == len,
            Self::Shared(s) => s.grow(len),
        }
    }

    pub fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(v) => v,
            other => other.to_vec(),
        }
    }

    pub fn shared(&self) -> Option<&Arc<SharedMemory>> {
        match self {
            Self::Shared(s) => Some(s),
            _ => None,
        }
    }

    pub fn update(&mut self, at: usize, size: usize, f: impl Fn(u64) -> Option<u64>) -> u64 {
        if let Self::Shared(s) = self {
            return s.update(at, size, f);
        }
        let cell = &mut self[at..at + size];
        let mut x = [0u8; 8];
        x[..size].copy_from_slice(cell);
        let old = u64::from_le_bytes(x);
        if let Some(new) = f(old) {
            cell.copy_from_slice(&new.to_le_bytes()[..size]);
        }
        old
    }
}

impl Deref for Backing {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::External(e) => e,
            Self::Shared(s) => unsafe { core::slice::from_raw_parts(s.ptr.as_ptr(), s.len()) },
        }
    }
}

impl DerefMut for Backing {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Owned(v) => v,
            Self::External(e) => e,
            Self::Shared(s) => unsafe { core::slice::from_raw_parts_mut(s.ptr.as_ptr(), s.len()) },
        }
    }
}

impl From<Vec<u8>> for Backing {
    fn from(v: Vec<u8>) -> Self {
        Self::Owned(v)
    }
}

impl From<External> for Backing {
    fn from(e: External) -> Self {
        Self::External(e)
    }
}

impl From<Arc<SharedMemory>> for Backing {
    fn from(s: Arc<SharedMemory>) -> Self {
        Self::Shared(s)
    }
}

impl fmt::Debug for Backing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Owned(_) => "Owned",
            Self::External(_) => "External",
            Self::Shared(_) => "Shared",
        };
        write!(f, "{kind}({} bytes)", self.len())
    }
}

pub struct External {
    ptr: NonNull<u8>,
    len: usize,
    #[expect(dead_code, reason = "only dropped along with the buffer")]
    owner: Box<dyn Send>,
}

unsafe impl Send for External {}

unsafe impl Sync for External {}

impl External {
    pub fn new<T: AsMut<[u8]> + Send + 'static>(owner: T) -> Self {
        let mut owner = Box::new(owner);
        let bytes = (*owner).as_mut();
        let (ptr, len) = (NonNull::new(bytes.as_mut_ptr()).unwrap_or(NonNull::dangling()), bytes.len());
        Self { ptr, len, owner }
    }

    pub unsafe fn from_raw(ptr: *mut u8, len: usize, owner: Box<dyn Send>) -> Self {
        Self { ptr: NonNull::new(ptr).unwrap_or(NonNull::dangling()), len, owner }
    }
}

impl Deref for External {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for External {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

pub struct SharedMemory {
    ptr: NonNull<u8>,
    len: AtomicUsize,
    cap: usize,
    max: Option<usize>,
    /// one for each isolate that made or grew it
    charges: Mutex<Vec<crate::Charge>>,
    waiters: OnceLock<Arc<waiters::WaitQueues>>,
    #[cfg(unix)]
    mapped: bool,
    /// the memory whose bytes these are, if they are not its own
    of: Option<Arc<Self>>,
}

unsafe impl Send for SharedMemory {}

unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    pub fn new(len: usize, max: Option<usize>) -> Option<Arc<Self>> {
        Self::charged(len, max, None)
    }

    /// As [`SharedMemory::new`], counted as `charge` until the last buffer on any thread lets go of it.
    pub fn charged(len: usize, max: Option<usize>, charge: Option<crate::Charge>) -> Option<Arc<Self>> {
        let cap = max.unwrap_or(len).max(len);
        let ptr = match cap {
            0 => NonNull::<u64>::dangling().cast(),
            _ if Self::maps(len, cap) => Self::map(cap)?,
            _ => NonNull::new(unsafe { alloc_zeroed(Layout::from_size_align(cap, SHARED_ALIGN).ok()?) })?,
        };
        Some(Arc::new(Self {
            ptr,
            len: AtomicUsize::new(len),
            cap,
            max,
            charges: Mutex::new(charge.into_iter().collect()),
            waiters: OnceLock::new(),
            #[cfg(unix)]
            mapped: Self::maps(len, cap),
            of: None,
        }))
    }

    /// Whether its bytes are mapped for it alone: when it may grow by much. A program's WebAssembly memory often may by gigabytes it never uses, and Linux
    /// refuses an allocation larger than the memory there is.
    fn maps(len: usize, cap: usize) -> bool {
        cfg!(unix) && cap - len >= LEAST_MAPPED
    }

    #[cfg(unix)]
    fn map(cap: usize) -> Option<NonNull<u8>> {
        let (access, flags) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE);
        let ptr = unsafe { libc::mmap(core::ptr::null_mut(), cap, access, flags, -1, 0) };
        if ptr == libc::MAP_FAILED { None } else { NonNull::new(ptr.cast()) }
    }

    #[cfg(not(unix))]
    fn map(_: usize) -> Option<NonNull<u8>> {
        None
    }

    /// The bytes there are now, as a memory that stays as long as it is: what a buffer over it has when the memory itself grows. They are the same bytes,
    /// and who waits at one of them is woken through either.
    pub fn window(self: &Arc<Self>) -> Arc<Self> {
        let len = self.len();
        let waiters = OnceLock::from(Arc::clone(self.waiters.get_or_init(Arc::default)));
        Arc::new(Self {
            ptr: self.ptr,
            len: AtomicUsize::new(len),
            cap: len,
            max: None,
            charges: Mutex::default(),
            waiters,
            #[cfg(unix)]
            mapped: false,
            of: Some(Arc::clone(self)),
        })
    }

    /// Where the bytes are: they never move.
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub fn len(&self) -> usize {
        self.len.load(Ordering::SeqCst)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn max(&self) -> Option<usize> {
        self.max
    }

    pub fn grow(&self, len: usize) -> bool {
        len <= self.cap && self.len.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| (len >= cur).then_some(len)).is_ok()
    }

    /// As [`SharedMemory::grow`], with `charge` for the new bytes: it stays until the last buffer on any thread lets go of them.
    pub(crate) fn grow_charged(&self, len: usize, charge: crate::Charge) -> bool {
        let mut charges = self.charges.lock().expect("charges are unpoisoned");
        let before = self.len();
        if !self.grow(len) {
            return false;
        }
        let mut charge = Some(charge);
        if let Some(charge) = &mut charge {
            // another thread may have grown it since the charge was made
            charge.resize(len - before);
        }
        for own in charges.iter_mut() {
            charge = charge.and_then(|c| own.merge(c));
        }
        charges.extend(charge);
        true
    }

    /// Makes it longer by `more` bytes, which `charge` counts, and gives the length before: of threads that do so at once, each has its own bytes. None,
    /// and nothing changed, when it cannot be that long.
    pub fn grow_by(&self, more: usize, charge: Option<crate::Charge>) -> Option<usize> {
        let before = self.len.try_update(Ordering::SeqCst, Ordering::SeqCst, |len| len.checked_add(more).filter(|&len| len <= self.cap)).ok()?;
        if let Some(mut charge) = charge {
            let mut charges = self.charges.lock().expect("charges are unpoisoned");
            for own in charges.iter_mut() {
                match own.merge(charge) {
                    Some(left) => charge = left,
                    None => return Some(before),
                }
            }
            charges.push(charge);
        }
        Some(before)
    }

    pub fn wait(&self, at: usize, size: usize, expected: u64, timeout: Option<Duration>, stop: &Termination) -> Result<WaitResult, Error> {
        self.waiters.get_or_init(Arc::default).wait(at, || self.update(at, size, |_| None) == expected, timeout, stop)
    }

    pub fn notify(&self, at: usize, limit: usize) -> usize {
        self.waiters.get().map_or(0, |queues| {
            let notice = queues.notify(at, limit, None);
            let count = notice.count;
            notice.wake();
            count
        })
    }

    /// Replaces the number of `size` bytes at `at` by what `f` makes of it, if anything, as one step for all threads. Gives the number before.
    pub fn update(&self, at: usize, size: usize, f: impl Fn(u64) -> Option<u64>) -> u64 {
        assert!(at + size <= self.len() && at.is_multiple_of(size), "atomic access out of bounds or misaligned");
        let p = unsafe { self.ptr.as_ptr().add(at) };
        macro_rules! rmw {
            ($atomic:ty, $int:ty) => {{
                #[allow(clippy::cast_ptr_alignment, reason = "naturally aligned, checked above")]
                let cell = unsafe { <$atomic>::from_ptr(p.cast::<$int>()) };
                let mut old = cell.load(Ordering::SeqCst);
                loop {
                    let Some(new) = f(u64::from(<$int>::from_le(old))) else { return u64::from(<$int>::from_le(old)) };
                    #[allow(clippy::cast_possible_truncation, reason = "an element is only `size` bytes")]
                    let new = (new as $int).to_le();
                    match cell.compare_exchange_weak(old, new, Ordering::SeqCst, Ordering::SeqCst) {
                        Ok(_) => return u64::from(<$int>::from_le(old)),
                        Err(cur) => old = cur,
                    }
                }
            }};
        }
        match size {
            1 => rmw!(AtomicU8, u8),
            2 => rmw!(AtomicU16, u16),
            4 => rmw!(AtomicU32, u32),
            8 => rmw!(AtomicU64, u64),
            _ => unreachable!("integer elements are 1 / 2 / 4 / 8 bytes"),
        }
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        if self.cap == 0 || self.of.is_some() {
            return;
        }
        #[cfg(unix)]
        if self.mapped {
            unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.cap) };
            return;
        }
        unsafe { dealloc(self.ptr.as_ptr(), Layout::from_size_align_unchecked(self.cap, SHARED_ALIGN)) }
    }
}

impl fmt::Debug for SharedMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedMemory({} of {} bytes)", self.len(), self.cap)
    }
}
