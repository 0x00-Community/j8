use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;

use crate::backing::waiters::BlockedWait;

#[derive(Debug, Default)]
pub struct Termination {
    state: AtomicU8,
    full: AtomicBool,
    blocked: Mutex<Option<BlockedWait>>,
}

pub(crate) struct Blocked<'a>(&'a Termination);

impl Drop for Blocked<'_> {
    fn drop(&mut self) {
        self.0.blocked.lock().expect("blocked waiter is unpoisoned").take();
    }
}

const REQUESTED: u8 = 1;
const UNWINDING: u8 = 2;
const TERMINATE: u8 = REQUESTED | UNWINDING;
const INTERRUPT: u8 = 4;
const COLLECT: u8 = 8;

impl Termination {
    pub(crate) fn blocked_wait(&self, wait: BlockedWait) -> Blocked<'_> {
        let old = self.blocked.lock().expect("blocked waiter is unpoisoned").replace(wait);
        debug_assert!(old.is_none(), "an agent can only block once");
        Blocked(self)
    }

    pub fn request(&self) {
        if self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == 0).then_some(s | REQUESTED)).is_ok() {
            let blocked = self.blocked.lock().expect("blocked waiter is unpoisoned").clone();
            if let Some(wait) = blocked {
                wait.wake();
            }
        }
    }

    pub fn cancel(&self) {
        self.state.fetch_and(!TERMINATE, Ordering::SeqCst);
    }

    pub fn is_set(&self) -> bool {
        self.state.load(Ordering::Relaxed) != 0
    }

    pub fn is_terminating(&self) -> bool {
        self.state.load(Ordering::Relaxed) & TERMINATE != 0
    }

    pub fn observe(&self) -> bool {
        if !self.is_set() {
            return false;
        }
        let _ = self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == REQUESTED).then_some(s & !TERMINATE | UNWINDING));
        self.is_terminating()
    }

    pub fn finish(&self) {
        let _ = self.state.try_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == UNWINDING).then_some(s & !TERMINATE));
    }

    pub fn interrupt(&self) {
        self.state.fetch_or(INTERRUPT, Ordering::SeqCst);
    }

    pub fn has_interrupt(&self) -> bool {
        self.state.load(Ordering::Relaxed) & INTERRUPT != 0
    }

    pub fn take_interrupt(&self) -> bool {
        self.state.fetch_and(!INTERRUPT, Ordering::SeqCst) & INTERRUPT != 0
    }

    pub fn request_collect(&self) {
        self.state.fetch_or(COLLECT, Ordering::SeqCst);
    }

    pub fn request_full_collect(&self) {
        self.full.store(true, Ordering::SeqCst);
        self.request_collect();
    }

    pub fn take_full_collect(&self) -> bool {
        self.full.swap(false, Ordering::SeqCst)
    }

    pub fn take_collect(&self) -> bool {
        self.state.fetch_and(!COLLECT, Ordering::SeqCst) & COLLECT != 0
    }

    pub fn as_ptr(&self) -> *const u8 {
        self.state.as_ptr().cast_const()
    }
}

#[derive(Clone, Debug)]
pub struct IsolateHandle(pub Arc<Termination>);

impl IsolateHandle {
    pub fn terminate(&self) {
        self.0.request();
    }

    pub fn cancel_terminate(&self) {
        self.0.cancel();
    }

    pub fn is_terminating(&self) -> bool {
        self.0.is_terminating()
    }
}
