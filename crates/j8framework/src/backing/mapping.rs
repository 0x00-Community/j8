use alloc::sync::Arc;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::ExternalMemory;

/// How much the process maps for memories that may grow: their bytes are only counted when they have them, but the addresses are everybody's.
const MOST: usize = 1 << 40;

/// How much of it the memories one isolate makes may take, so that it does not take what the others need.
const MOST_OF_ONE: usize = MOST / 8;

static TAKEN: AtomicUsize = AtomicUsize::new(0);

/// Addresses taken for a memory, given back when it is dropped.
struct Addresses {
    bytes: usize,
    maker: Option<Arc<ExternalMemory>>,
}

impl Addresses {
    fn take(bytes: usize, maker: Option<Arc<ExternalMemory>>) -> Option<Self> {
        let within = |most: usize| move |all: usize| all.checked_add(bytes).filter(|&all| all <= most);
        if let Some(maker) = &maker {
            maker.mapped.try_update(Ordering::Relaxed, Ordering::Relaxed, within(MOST_OF_ONE)).ok()?;
        }
        if TAKEN.try_update(Ordering::Relaxed, Ordering::Relaxed, within(MOST)).is_err() {
            if let Some(maker) = &maker {
                maker.mapped.fetch_sub(bytes, Ordering::Relaxed);
            }
            return None;
        }
        Some(Self { bytes, maker })
    }
}

impl Drop for Addresses {
    fn drop(&mut self) {
        TAKEN.fetch_sub(self.bytes, Ordering::Relaxed);
        if let Some(maker) = &self.maker {
            maker.mapped.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

/// Zeroed bytes of their own pages, which take memory only once they are written to.
pub(super) struct Mapping {
    pub(super) ptr: NonNull<u8>,
    bytes: usize,
    _addresses: Addresses,
}

impl Mapping {
    /// `bytes` of them for a memory that the isolate of `maker` makes.
    pub(super) fn new(bytes: usize, maker: Option<Arc<ExternalMemory>>) -> Option<Self> {
        let addresses = Addresses::take(bytes, maker)?;
        Some(Self { ptr: Self::map(bytes)?, bytes, _addresses: addresses })
    }

    /// Whether the memories of this isolate have half the addresses it may take: time to look for those nobody has any more.
    pub(crate) fn crowded(maker: &ExternalMemory) -> bool {
        let own = maker.mapped.load(Ordering::Relaxed);
        own > MOST_OF_ONE / 2 || own > 0 && TAKEN.load(Ordering::Relaxed) > MOST / 2
    }

    #[cfg(unix)]
    fn map(bytes: usize) -> Option<NonNull<u8>> {
        let (access, flags) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE);
        let ptr = unsafe { libc::mmap(core::ptr::null_mut(), bytes, access, flags, -1, 0) };
        if ptr == libc::MAP_FAILED { None } else { NonNull::new(ptr.cast()) }
    }

    #[cfg(unix)]
    fn unmap(ptr: NonNull<u8>, bytes: usize) {
        unsafe { libc::munmap(ptr.as_ptr().cast(), bytes) };
    }

    #[cfg(not(unix))]
    fn map(_: usize) -> Option<NonNull<u8>> {
        None
    }

    #[cfg(not(unix))]
    fn unmap(_: NonNull<u8>, _: usize) {}
}

impl Drop for Mapping {
    fn drop(&mut self) {
        Self::unmap(self.ptr, self.bytes);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const LARGE: usize = 1 << 32;

    #[test]
    fn what_one_isolate_takes_leaves_enough_for_others() {
        let (one, other) = (Arc::<ExternalMemory>::default(), Arc::<ExternalMemory>::default());
        let all: Vec<_> = core::iter::from_fn(|| Mapping::new(LARGE, Some(Arc::clone(&one)))).collect();
        assert_eq!(all.len(), MOST_OF_ONE / LARGE);
        assert!(Mapping::crowded(&one) && !Mapping::crowded(&other));
        assert!(Mapping::new(LARGE, Some(other)).is_some());
        drop(all);
        assert!(!Mapping::crowded(&one) && Mapping::new(LARGE, Some(one)).is_some());
    }
}
