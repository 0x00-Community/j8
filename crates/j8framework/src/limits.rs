use alloc::sync::Arc;
use core::cell::Cell;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::{GcScope, Mutation, Scope, Termination};

#[derive(Debug, Default)]
pub struct ExternalMemory(AtomicUsize);

impl ExternalMemory {
    pub fn bytes(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub struct Charge {
    account: Arc<ExternalMemory>,
    bytes: usize,
}

impl Charge {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn resize(&mut self, bytes: usize) {
        if bytes > self.bytes {
            self.account.0.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            self.account.0.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.account.0.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) trait Judge {
    fn current(&self) -> usize;

    fn pending(&self) -> &Cell<bool>;

    fn exceeded(&self, used: usize) -> bool;
}

#[derive(Clone, Copy)]
pub struct Limits<'x> {
    stop: &'x Termination,
    heap: Option<&'x (dyn Judge + 'x)>,
    external: &'x Arc<ExternalMemory>,
}

impl<'x> Limits<'x> {
    pub(crate) fn new(stop: &'x Termination, heap: Option<&'x (dyn Judge + 'x)>, external: &'x Arc<ExternalMemory>) -> Self {
        Self { stop, heap, external }
    }

    pub fn stop(&self) -> &'x Termination {
        self.stop
    }

    pub fn external_memory(&self) -> usize {
        self.external.bytes()
    }

    fn used(&self, gc: &GcScope<'_>) -> usize {
        gc.used().saturating_add(self.external.bytes())
    }

    fn arm(&self, gc: &GcScope<'_>, limit: usize) {
        gc.set_limit(Some(limit.saturating_sub(self.external.bytes())));
    }

    #[must_use]
    pub fn charge(&self, mc: &Mutation<'_>, bytes: usize) -> Option<Charge> {
        let mut charge = Charge { account: Arc::clone(self.external), bytes: 0 };
        self.grow(&mut charge, mc, bytes).then_some(charge)
    }

    #[must_use]
    pub fn grow(&self, charge: &mut Charge, mc: &Mutation<'_>, bytes: usize) -> bool {
        debug_assert!(Arc::ptr_eq(&charge.account, self.external), "a charge grows on the isolate it was made on");
        let gc = mc.gc_scope();
        if let Some(limit) = self.heap {
            let used = self.used(gc).saturating_add(bytes.saturating_sub(charge.bytes));
            if (bytes > limit.current() && limit.exceeded(bytes)) || (used > limit.current().saturating_mul(2) && limit.exceeded(used)) {
                self.stop.request();
                return false;
            }
        }
        charge.resize(bytes);
        self.check(gc);
        true
    }

    #[must_use]
    pub fn poll(&self, mc: &Mutation<'_>) -> bool {
        if !self.stop.is_set() {
            return false;
        }
        if self.heap.is_some() {
            let gc = mc.gc_scope();
            self.check(gc);
            self.defer(gc);
        }
        self.stop.observe()
    }

    pub(crate) fn check(&self, gc: &GcScope<'_>) {
        let Some(limit) = self.heap else { return };
        if self.used(gc) > limit.current() {
            limit.pending().set(true);
            self.stop.request_collect();
        } else {
            self.arm(gc, limit.current());
        }
    }

    pub(crate) fn defer(&self, gc: &GcScope<'_>) {
        let Some(limit) = self.heap else { return };
        if !limit.pending().get() {
            return;
        }
        let doubled = limit.current().saturating_mul(2);
        if self.used(gc) > doubled {
            self.recheck(gc);
        } else {
            self.arm(gc, doubled);
        }
    }

    pub(crate) fn recheck(&self, gc: &GcScope<'_>) {
        let Some(limit) = self.heap else { return };
        if !limit.pending().replace(false) {
            return;
        }
        if limit.exceeded(self.used(gc)) {
            self.stop.request();
        } else {
            self.arm(gc, limit.current());
        }
    }
}

impl<'x> Scope<'_, 'x> {
    pub fn limits(&self) -> Limits<'x> {
        Limits::new(self.stop, self.heap_limit.map(|l| l as &'x (dyn Judge + 'x)), self.external)
    }
}
