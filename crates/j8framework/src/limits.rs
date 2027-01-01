use alloc::sync::Arc;
use core::cell::Cell;
use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::isolate::LIMIT_WATCH;
use crate::{Error, ErrorKind, GcScope, Mutation, Scope, Termination};

/// How much more memory objects may take outside the heap after a full collection before another one is due.
const COLLECT_STEP: usize = 64 << 20;
/// Smaller buffers are not counted: the object that owns one takes about as much of the heap.
const SMALLEST_COUNTED: usize = 256;

/// The first storage unit past `bound` bytes, where the heap's hook for its limit waits.
pub(crate) fn level(bound: usize) -> NonZeroUsize {
    NonZeroUsize::MIN.saturating_add(bound / paragc::BYTES_PER_SU)
}

#[derive(Debug)]
pub struct ExternalMemory {
    bytes: AtomicUsize,
    /// what the heap's objects keep outside it, part of the heap as far as its limit goes
    held: AtomicUsize,
    /// taken since the last full collection, whatever was given back meanwhile
    taken: AtomicUsize,
    due: AtomicUsize,
    /// the addresses that memories made here which may grow take
    pub(crate) mapped: AtomicUsize,
    full_collections: AtomicU64,
    /// the last full collection ran inside a script, whose registers may have held what is garbage once it ends
    in_script: AtomicBool,
}

impl Default for ExternalMemory {
    fn default() -> Self {
        Self {
            bytes: AtomicUsize::new(0),
            held: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            due: AtomicUsize::new(COLLECT_STEP),
            mapped: AtomicUsize::new(0),
            full_collections: AtomicU64::new(0),
            in_script: AtomicBool::new(false),
        }
    }
}

impl ExternalMemory {
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn held(&self) -> usize {
        self.held.load(Ordering::Relaxed)
    }

    fn all(&self) -> usize {
        self.bytes().saturating_add(self.held())
    }

    pub(crate) fn collection_due(&self) -> bool {
        self.taken.load(Ordering::Relaxed) >= self.due.load(Ordering::Relaxed)
    }

    /// As [`ExternalMemory::collection_due`], between tasks.
    pub(crate) fn idle_collection_due(&self) -> bool {
        self.collection_due() || (self.in_script.load(Ordering::Relaxed) && self.all() >= COLLECT_STEP)
    }

    /// Only a full collection frees all that nothing holds, so only one moves the point where the next is due.
    pub(crate) fn collected(&self, full_collections: u64, in_script: bool) {
        if self.full_collections.swap(full_collections, Ordering::Relaxed) != full_collections {
            self.in_script.store(in_script, Ordering::Relaxed);
            self.taken.store(0, Ordering::Relaxed);
            self.due.store(COLLECT_STEP.max(self.all() / 2), Ordering::Relaxed);
        }
    }
}

#[derive(Debug)]
pub struct Charge {
    account: Arc<ExternalMemory>,
    bytes: usize,
    held: bool,
}

impl Charge {
    fn nothing(account: &Arc<ExternalMemory>, held: bool) -> Self {
        Self { account: Arc::clone(account), bytes: 0, held }
    }

    fn counter(&self) -> &AtomicUsize {
        if self.held { &self.account.held } else { &self.account.bytes }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn resize(&mut self, bytes: usize) {
        if bytes > self.bytes {
            self.counter().fetch_add(bytes - self.bytes, Ordering::Relaxed);
            self.account.taken.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            self.counter().fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }

    /// Take over what `other` counts, unless it is counted somewhere else: then it comes back.
    pub(crate) fn merge(&mut self, mut other: Self) -> Option<Self> {
        if !Arc::ptr_eq(&self.account, &other.account) || self.held != other.held {
            return Some(other);
        }
        self.bytes += core::mem::take(&mut other.bytes);
        None
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.counter().fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub(crate) trait Judge {
    fn current(&self) -> usize;

    fn pending(&self) -> &Cell<bool>;

    fn exceeded(&self, used: usize) -> bool;

    /// Whether memory outside the heap has room of its own, so that the limit is the heap's alone.
    fn has_rooms(&self) -> bool;

    /// Whether the host grants room for `want` bytes outside the heap.
    fn grants(&self, want: usize) -> bool;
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

    /// What the heap's objects keep outside it (see [`Limits::hold`]), part of what the heap uses but not of what [`GcScope::used`] or its stats say.
    pub fn held_memory(&self) -> usize {
        self.external.held()
    }

    fn used(&self, gc: &GcScope<'_>) -> usize {
        gc.effective().saturating_add(self.outside())
    }

    fn arm(&self, gc: &GcScope<'_>, limit: usize) {
        gc.set_su_level(LIMIT_WATCH, 0, Some(level(limit.saturating_sub(self.outside()))));
    }

    /// The memory outside the heap that takes the heap's room.
    fn outside(&self) -> usize {
        self.external.held().saturating_add(if self.heap.is_some_and(Judge::has_rooms) { 0 } else { self.external.bytes() })
    }

    #[must_use]
    pub fn charge(&self, mc: &Mutation<'_>, bytes: usize) -> Option<Charge> {
        let mut charge = Charge::nothing(self.external, false);
        self.grow(&mut charge, mc, bytes).then_some(charge)
    }

    /// A shared memory made here, whose bytes `charge` counts until the last buffer on any thread lets go of it. None when there is no room for it: one that
    /// may grow takes addresses for all it may have, and an isolate's memories get so many together. No other count shows those, so the heap is collected
    /// soon once half of them are taken.
    pub fn shared_memory(&self, len: usize, max: Option<usize>, charge: Option<Charge>) -> Option<Arc<crate::SharedMemory>> {
        let memory = crate::SharedMemory::made(len, max, charge, Some(self.external));
        if crate::SharedMemory::crowded(self.external) {
            self.stop.request_full_collect();
        }
        memory
    }

    /// Count `bytes` that an object of the heap keeps outside it, as a WebAssembly array does, as part of the heap. None when they would take it past twice
    /// the limit: that is where [`Limits::poll`] stops what grows it in small steps while nothing can be collected.
    #[must_use]
    pub fn hold(&self, mc: &Mutation<'_>, bytes: usize) -> Option<Charge> {
        if let Some(limit) = self.heap
            && self.used(mc.gc_scope()).saturating_add(bytes) > limit.current().saturating_mul(2)
        {
            self.stop.request_full_collect();
            return None;
        }
        Some(self.hold_few(mc, bytes))
    }

    /// Bring what `charge` holds up to `bytes`, as [`Limits::hold`] does. False, and nothing changed, when there is no room for them.
    #[must_use]
    pub fn hold_up_to(&self, charge: &mut Option<Charge>, mc: &Mutation<'_>, bytes: usize) -> bool {
        let more = bytes.saturating_sub(charge.as_ref().map_or(0, Charge::bytes));
        if more == 0 {
            return true;
        }
        let Some(taken) = self.hold(mc, more) else { return false };
        *charge = match charge.take() {
            Some(mut own) => {
                let other = own.merge(taken);
                debug_assert!(other.is_none(), "a charge is held on the isolate it was made on");
                Some(own)
            }
            None => Some(taken),
        };
        true
    }

    /// As [`Limits::hold`] for so few bytes that they need not be refused: the next check of the limit sees them.
    #[must_use]
    pub fn hold_few(&self, mc: &Mutation<'_>, bytes: usize) -> Charge {
        let mut charge = Charge::nothing(self.external, true);
        charge.resize(bytes);
        self.took(mc.gc_scope());
        charge
    }

    /// Change `charge` to `bytes`. False, and nothing changed, when that takes more than there is: past the room the host grants, or without one past the
    /// limit, which the callback may raise.
    #[must_use]
    pub fn grow(&self, charge: &mut Charge, mc: &Mutation<'_>, bytes: usize) -> bool {
        self.grow_unless(charge, mc, bytes, |limit, used| limit.exceeded(used))
    }

    /// As [`Limits::grow`], but a buffer does not raise the limit.
    fn grow_buffer(&self, charge: &mut Charge, mc: &Mutation<'_>, bytes: usize) -> bool {
        self.grow_unless(charge, mc, bytes, |limit, used| used > limit.current())
    }

    fn grow_unless(&self, charge: &mut Charge, mc: &Mutation<'_>, bytes: usize, over: impl FnOnce(&dyn Judge, usize) -> bool) -> bool {
        debug_assert!(Arc::ptr_eq(&charge.account, self.external), "a charge grows on the isolate it was made on");
        let gc = mc.gc_scope();
        let more = bytes.saturating_sub(charge.bytes);
        if more > 0
            && let Some(limit) = self.heap
        {
            let refused = if limit.has_rooms() { !limit.grants(self.external.bytes().saturating_add(more)) } else { over(limit, self.used(gc).saturating_add(more)) };
            if refused {
                // what is garbage by now is gone when it is asked for again
                self.stop.request_full_collect();
                return false;
            }
        }
        charge.resize(bytes);
        self.took(gc);
        true
    }

    fn took(&self, gc: &GcScope<'_>) {
        if self.external.collection_due() || self.could_fill_the_limit(gc) {
            self.stop.request_full_collect();
        }
        self.check(gc);
    }

    /// Whether what was taken since the last full collection could fill what the limit leaves: then the next refusal may be for garbage.
    fn could_fill_the_limit(&self, gc: &GcScope<'_>) -> bool {
        self.heap.is_some_and(|limit| !limit.has_rooms() && self.external.taken.load(Ordering::Relaxed) >= limit.current().saturating_sub(self.used(gc)))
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

    /// Count the bytes a buffer is about to own, or refuse them with a `RangeError`. The buffer keeps the charge: dropping it gives the bytes back.
    pub fn charge_buffer(&self, bytes: usize) -> Result<Option<Charge>, Error> {
        let mut charge = None;
        if self.recharge_buffer(&mut charge, bytes) { Ok(charge) } else { Err(self.throw(ErrorKind::Range, "Array buffer allocation failed")) }
    }

    /// Change what a buffer is charged to `bytes`. False, and nothing changed, when they are refused.
    pub fn recharge_buffer(&self, charge: &mut Option<Charge>, bytes: usize) -> bool {
        if let Some(charge) = charge {
            return self.limits().grow_buffer(charge, self.mc, bytes);
        }
        if bytes < SMALLEST_COUNTED {
            return true;
        }
        let mut made = Charge::nothing(self.external, false);
        let granted = self.limits().grow_buffer(&mut made, self.mc, bytes);
        *charge = granted.then_some(made);
        granted
    }

    /// Grow `memory` to `len` bytes, which it counts itself: other buffers, on this thread or another, may keep it when the one that grew it is gone. False,
    /// and nothing changed, when it cannot be that long or the bytes are refused.
    pub fn grow_shared_buffer(&self, memory: &crate::SharedMemory, len: usize) -> bool {
        let mut charge = Charge::nothing(self.external, false);
        self.limits().grow_buffer(&mut charge, self.mc, len.saturating_sub(memory.len())) && memory.grow_charged(len, charge)
    }

    /// After a collection: when the next is due for what buffers take, and room they no longer need goes back to the host.
    pub fn settle_external(&self) {
        let stats = self.mc.gc_scope().stats();
        self.external.collected(stats.collections - stats.young_collections, true);
        if let Some(limit) = self.heap_limit {
            limit.settle(self.external.bytes());
        }
    }
}
