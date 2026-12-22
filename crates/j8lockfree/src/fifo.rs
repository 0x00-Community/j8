use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use crate::segments::Segments;

/// Nothing in it yet.
const EMPTY: u8 = 0;
/// The value is there.
const FULL: u8 = 1;
/// A `pop` came before the value did and gave the slot up.
const SKIPPED: u8 = 2;

struct Slot<T> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self { state: AtomicU8::new(EMPTY), value: UnsafeCell::new(MaybeUninit::uninit()) }
    }
}

/// A queue for any number of threads at both ends, where nobody waits for anybody: a `pop` that gets to a slot whose `push` is still under way
/// skips it, and that `push` takes its value to a later slot. A `push` that has returned is always seen, and in order.
pub struct Fifo<T> {
    head: AtomicUsize,
    tail: AtomicUsize,
    slots: Segments<Slot<T>>,
}

unsafe impl<T: Send> Sync for Fifo<T> {}

unsafe impl<T: Send> Send for Fifo<T> {}

impl<T> Default for Fifo<T> {
    fn default() -> Self {
        Self { head: AtomicUsize::new(0), tail: AtomicUsize::new(0), slots: Segments::default() }
    }
}

impl<T> Fifo<T> {
    pub fn push(&self, value: T) {
        let mut value = value;
        loop {
            let slot = self.slots.slot(self.tail.fetch_add(1, Ordering::AcqRel));
            unsafe { (*slot.value.get()).write(value) };
            if slot.state.swap(FULL, Ordering::AcqRel) == EMPTY {
                return;
            }
            // Skipped: nobody else looks at the slot any more, so the value is still ours.
            value = unsafe { (*slot.value.get()).assume_init_read() };
        }
    }

    pub fn pop(&self) -> Option<T> {
        let mut head = self.head.load(Ordering::Acquire);
        loop {
            if head >= self.tail.load(Ordering::Acquire) {
                return None;
            }
            match self.head.compare_exchange_weak(head, head + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let slot = self.slots.slot(head);
                    if slot.state.swap(SKIPPED, Ordering::AcqRel) == FULL {
                        return Some(unsafe { (*slot.value.get()).assume_init_read() });
                    }
                    head = self.head.load(Ordering::Acquire);
                }
                Err(h) => head = h,
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.head.load(Ordering::Acquire) >= self.tail.load(Ordering::Acquire)
    }

    pub fn compact(&mut self) {
        let rest: Vec<T> = core::iter::from_fn(|| self.pop()).collect();
        self.slots.release();
        *self.head.get_mut() = 0;
        *self.tail.get_mut() = 0;
        for v in rest {
            self.push(v);
        }
    }
}

impl<T> Drop for Fifo<T> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}
