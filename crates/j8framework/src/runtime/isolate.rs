use alloc::sync::Arc;
use core::cell::{Cell, RefCell};
use core::num::NonZeroUsize;

use j8lockfree::Fifo;
use paragc::{BYTES_PER_SU, SuEdge, SuMeasure, SuTrigger, SuUsage};

use crate::{AsyncJob, Heap, IsolateHandle, Mutation, Platform, Profiler, Realms, Scope, ScopeGlobal, Termination, ValueBrand, rebrand, rebrand_ref};
#[cfg(all(target_os = "linux", feature = "crossheap"))]
use crate::{Erased, ScopeLocal, erase};

#[cfg(all(target_os = "linux", feature = "crossheap"))]
paragc::brand!(pub ErasedBrand = for<'heap, 'scope> Erased);

#[cfg(all(target_os = "linux", feature = "crossheap"))]
#[derive(Default)]
pub struct Shares<'i> {
    cross: Option<paragc::CrossHeap<'i>>,
    next: u64,
    pending: Vec<(u64, ScopeGlobal<'i, ErasedBrand>)>,
    signed: Vec<(u64, Option<paragc::Signature>)>,
}

#[cfg(all(target_os = "linux", feature = "crossheap"))]
impl<'i> Shares<'i> {
    pub fn share<'scope, T: crate::Trace>(&mut self, mc: &Mutation<'scope>, gc: ScopeLocal<'scope, T>) -> u64 {
        let ticket = self.next;
        self.next += 1;
        self.pending.push((ticket, mc.stash::<ErasedBrand>(erase(gc))));
        ticket
    }

    fn due(&self, heap: &Heap<'i>) -> bool {
        self.cross.is_some() && (heap.promotion_pending() || !self.pending.is_empty())
    }

    fn settle(&mut self, heap: &mut Heap<'i>) {
        let Some(cross) = &self.cross else { return };
        let pending = core::mem::take(&mut self.pending);
        let signed: Vec<_> = heap.scope(|m| cross.scope(|cm| pending.iter().map(|(ticket, root)| (*ticket, cm.sign_promoted(m.scope_in(root)))).collect()));
        self.signed.extend(signed);
    }
}

#[derive(Default)]
pub struct Parked<'i> {
    next: u64,
    held: Vec<(u64, ScopeGlobal<'i, ValueBrand>)>,
}

impl<'i> Parked<'i> {
    pub fn park(&mut self, root: ScopeGlobal<'i, ValueBrand>) -> u64 {
        let ticket = self.next;
        self.next += 1;
        self.held.push((ticket, root));
        ticket
    }

    pub fn unpark(&mut self, ticket: u64) -> Option<ScopeGlobal<'i, ValueBrand>> {
        let at = self.held.iter().position(|(t, _)| *t == ticket)?;
        Some(self.held.swap_remove(at).1)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CreateParams {
    pub profile: bool,
    pub event_loop: bool,
    /// Allow synchronous Atomics.wait on this agent's dedicated thread.
    pub allow_atomics_wait: bool,
    pub collector_threads: Option<NonZeroUsize>,
    pub stack_size: Option<NonZeroUsize>,
    pub collect_threshold: Option<NonZeroUsize>,
}

impl CreateParams {
    pub(crate) const DEFAULT_STACK_SIZE: usize = 984 << 10;
}

const COLLECT_FRACTION: usize = 2;

/// The number of the heap's hook that interrupts what runs once the heap is past its limit.
const LIMIT_WATCH: u32 = 0;

pub type HeapLimitCallback<'p> = Box<dyn FnMut(usize, usize) -> usize + Send + 'p>;

/// Room for buffers beside the heap limit, from a budget the host keeps: called with the room held and the room wanted, it returns the room granted. A
/// buffer that needs more room asks for the bytes all buffers would then hold, and is refused with a `RangeError` when the room granted is less; after a
/// collection that left most of the room unused, the isolate asks for less, and the host takes back what is above the room it returns. Unlike
/// [`HeapLimitCallback`] it is asked in the middle of running code, which then goes on, so it must not stop the isolate. When the budget is short it may
/// wait a bounded time for other isolates to give room back (see `Reclaimer`), but never for work of this isolate's own thread.
pub type HeapRoomCallback<'p> = Box<dyn FnMut(usize, usize) -> usize + Send + 'p>;

/// Room kept for buffers past what they hold after a collection, so that a few new ones do not ask the host again at once.
const ROOM_KEPT: usize = 8 << 20;

pub(crate) struct HeapLimit<'p> {
    current: Cell<usize>,
    initial: usize,
    callback: RefCell<Option<HeapLimitCallback<'p>>>,
    rooms: RefCell<Option<HeapRoomCallback<'p>>>,
    room: Cell<usize>,
    collected_at: Cell<usize>,
    pending: Cell<bool>,
    stopped: Cell<bool>,
}

impl HeapLimit<'_> {
    /// Whether the heap, using `used` bytes of which buffers hold `external`, is over what it may hold (see [`HeapLimit::bound`]), after asking the
    /// callback to raise the limit.
    pub(crate) fn exceeded(&self, used: usize, external: usize) -> bool {
        let mut callback = self.callback.borrow_mut();
        let mut current = self.current.get();
        while used > self.bound_at(current, external) {
            let Some(raise) = callback.as_mut() else { return true };
            let raised = raise(current, self.initial);
            self.current.set(raised);
            if raised <= current {
                return true;
            }
            current = raised;
        }
        false
    }

    pub(crate) fn current(&self) -> usize {
        self.current.get()
    }

    /// What the heap may hold while buffers hold `external` bytes: without a room callback the limit, which buffers share with objects; with one the limit
    /// for its objects and what buffers hold of the room granted to them, so that room taken for buffers is never room for objects and the reverse.
    pub(crate) fn bound(&self, external: usize) -> usize {
        self.bound_at(self.current.get(), external)
    }

    fn bound_at(&self, current: usize, external: usize) -> usize {
        if self.rooms.borrow().is_none() {
            return current;
        }
        current.saturating_add(external.min(self.room.get()))
    }

    /// Has the heap interrupt what runs once its objects take more than `bound` bytes.
    pub(crate) fn arm(gc: &crate::GcScope<'_>, bound: usize) {
        gc.set_su_level(LIMIT_WATCH, 0, Some(Self::level(bound)));
    }

    /// The first storage unit past `bound` bytes.
    fn level(bound: usize) -> NonZeroUsize {
        NonZeroUsize::MIN.saturating_add(bound / BYTES_PER_SU)
    }

    /// Whether the heap, now using `used` bytes of which buffers hold `external`, may take `bytes` more outside it (a buffer's bytes). With a room callback
    /// buffers are kept to the room it grants, and the limit is left to the heap's objects; without one they share the limit with them. A buffer never takes
    /// the heap past what it may hold, as no collection can run inside an allocation to free what it would need, and a heap past it after a collection stops
    /// the isolate.
    pub(crate) fn admits(&self, used: usize, external: usize, bytes: usize) -> bool {
        let mut rooms = self.rooms.borrow_mut();
        let Some(ask) = rooms.as_mut() else { return used.saturating_add(bytes) <= self.current.get() };
        let want = external.saturating_add(bytes);
        let room = self.room.get();
        if want <= room {
            return true;
        }
        let granted = ask(room, want);
        self.room.set(granted);
        granted >= want
    }

    /// After a collection, give back buffer room that what buffers still hold leaves mostly unused; when another isolate asked for the collection
    /// (`short`), the budget is short, and all room past what buffers hold goes back.
    pub(crate) fn settle(&self, external: usize, short: bool) {
        let mut rooms = self.rooms.borrow_mut();
        let Some(ask) = rooms.as_mut() else { return };
        let room = self.room.get();
        if short {
            if room > external {
                self.room.set(ask(room, external).min(room));
            }
            return;
        }
        let keep = external.saturating_add(external / 2).saturating_add(ROOM_KEPT);
        if room > keep.saturating_mul(2) {
            self.room.set(ask(room, keep).min(room));
        }
    }

    /// Give all buffer room back to the host, as when the room callback is replaced or removed, the limit is, or the isolate is dropped.
    fn give_back(&self) {
        let room = self.room.replace(0);
        if room > 0
            && let Ok(mut rooms) = self.rooms.try_borrow_mut()
            && let Some(ask) = rooms.as_mut()
        {
            ask(room, 0);
        }
    }

    pub(crate) fn pending(&self) -> &Cell<bool> {
        &self.pending
    }

    /// Set when the limit stopped the isolate: what the stopped code held is garbage now, and is collected when the isolate is left.
    pub(crate) fn stopped(&self) -> &Cell<bool> {
        &self.stopped
    }
}

impl Drop for HeapLimit<'_> {
    fn drop(&mut self) {
        self.give_back();
    }
}

pub struct Isolate<'p> {
    platform: &'p dyn Platform,
    heap: Heap<'p>,
    generation: u64,
    profiler: Profiler,
    spawned: Option<Fifo<AsyncJob<'p>>>,
    timers: Option<crate::Timers<'p>>,
    stop: Arc<Termination>,
    exception: Option<ScopeGlobal<'p, ValueBrand>>,
    parked: core::cell::RefCell<Parked<'p>>,
    async_waits: crate::backing::wait_async::AsyncWaits<'p>,
    heap_limit: Option<HeapLimit<'p>>,
    heap_room: Option<HeapRoomCallback<'p>>,
    ran: bool,
    stack_size: usize,
    allow_atomics_wait: bool,
    realms: Realms<'p>,
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    shares: Shares<'p>,
}

impl<'p> Isolate<'p> {
    pub fn new(platform: &'p dyn Platform, params: CreateParams) -> Self {
        let mut profiler = Profiler::default();
        profiler.enable(params.profile);
        let mut heap = unsafe { Heap::new_unchecked(params.collector_threads.unwrap_or_else(|| NonZeroUsize::new(platform.threads()).unwrap_or(NonZeroUsize::MIN))) };
        heap.set_parallel_drop(false);
        let stop: Arc<Termination> = Arc::default();
        let due = Arc::clone(&stop);
        heap.on_collect_needed(move || due.request_collect());
        heap.set_collect_threshold(params.collect_threshold);
        Self {
            platform,
            heap,
            generation: 0,
            profiler,
            spawned: params.event_loop.then(Fifo::default),
            timers: params.event_loop.then(crate::Timers::default),
            stop,
            exception: None,
            parked: core::cell::RefCell::default(),
            async_waits: crate::backing::wait_async::AsyncWaits::default(),
            heap_limit: None,
            heap_room: None,
            ran: false,
            allow_atomics_wait: params.allow_atomics_wait,
            stack_size: params.stack_size.map_or(CreateParams::DEFAULT_STACK_SIZE, NonZeroUsize::get),
            realms: Realms::default(),
            #[cfg(all(target_os = "linux", feature = "crossheap"))]
            shares: Shares::default(),
        }
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub fn attach_cross_heap(&mut self, cross: paragc::CrossHeap<'p>) -> std::io::Result<()> {
        self.heap.attach_cross_heap(&cross)?;
        self.shares.cross = Some(cross);
        Ok(())
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub fn cross_heap(&self) -> Option<&paragc::CrossHeap<'p>> {
        self.shares.cross.as_ref()
    }

    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub fn take_signatures(&mut self) -> Vec<(u64, Option<paragc::Signature>)> {
        core::mem::take(&mut self.shares.signed)
    }

    pub fn handle(&self) -> IsolateHandle {
        IsolateHandle(Arc::clone(&self.stop))
    }

    pub fn gc_cycles(&self) -> u64 {
        self.generation
    }

    pub fn profiler(&self) -> &Profiler {
        &self.profiler
    }

    pub fn take_timers(&self) -> Vec<crate::TimerRequest<'p>> {
        self.timers.as_ref().map_or_default(crate::Timers::take)
    }

    pub fn take_spawned(&self) -> Vec<AsyncJob<'p>> {
        self.spawned.as_ref().map_or_default(|q| core::iter::from_fn(|| q.pop()).collect())
    }

    /// A realm of a new agent. [`Scope::create_realm`] makes the others of that agent.
    pub fn create_context(&mut self, intrinsics: &dyn crate::Intrinsics) -> ScopeGlobal<'p, crate::ContextBrand> {
        let generation = self.generation;
        let realms = &self.realms;
        let cx = self.heap.scope(|s| {
            let s: &paragc::Scope<'_, '_> = s;
            let mc = unsafe { Mutation::new(rebrand_ref(s), generation) };
            let realms: &Realms<'_> = unsafe { rebrand_ref(realms) };
            mc.stash::<crate::ContextBrand>(realms.create(&mc, intrinsics, None))
        });
        self.after_enter();
        cx
    }

    pub fn enter<R>(&mut self, cx: &ScopeGlobal<'p, crate::ContextBrand>, invoke: &dyn for<'s> crate::Invoke<'s>, f: impl for<'scope> FnOnce(&mut Scope<'scope, '_>) -> R) -> R {
        let (platform, profiler, generation, stop, stack_size) = (self.platform, &mut self.profiler, self.generation, &*self.stop, self.stack_size);
        let allow_atomics_wait = self.allow_atomics_wait;
        let spawned = self.spawned.as_ref();
        let timers = self.timers.as_ref();
        let parked = &self.parked;
        let async_waits = &self.async_waits;
        let heap_limit = self.heap_limit.as_ref();
        let realms = &self.realms;
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        let shares = &mut self.shares;
        self.ran = true;
        let carried = self.exception.take();
        let mut left = None;
        let mut collected = generation;
        let r = self.heap.scope(|s| {
            let s: &paragc::Scope<'_, '_> = s;
            let mc = unsafe { Mutation::new(rebrand_ref(s), generation) };
            if let Some(e) = &carried {
                let v = *mc.fetch(e);
                let _ = mc.raise(v);
            }
            let r = f(&mut Scope {
                mc: &mc,
                platform,
                profiler,
                context: mc.fetch(cx),
                new_target: crate::Value::Undefined,
                invoke,
                spawned: spawned.map(|q| unsafe { rebrand_ref(q) }),
                timers: timers.map(|t| unsafe { rebrand_ref(t) }),
                stop,
                parked: unsafe { rebrand_ref(parked) },
                async_waits: unsafe { rebrand_ref(async_waits) },
                spare_regs: Vec::new(),
                heap_limit: heap_limit.map(|l| unsafe { rebrand_ref(l) }),
                stack_limit: Scope::stack_limit_here(stack_size),
                allow_atomics_wait,
                joining: crate::Visiting::default(),
                gc_safe: core::cell::Cell::new(false),
                handles: Vec::new(),
                several_realms: realms.are_several(),
                realms: unsafe { rebrand_ref(realms) },
                #[cfg(all(target_os = "linux", feature = "crossheap"))]
                shares: unsafe { &mut *core::ptr::from_mut(shares).cast() },
            });
            if let Some(v) = mc.take_exception() {
                left = Some(mc.stash::<ValueBrand>(mc.alloc(v)));
            }
            collected = mc.generation();
            r
        });
        self.generation = collected;
        self.exception = left.map(|g| unsafe { rebrand(g) });
        self.after_enter();
        r
    }

    pub fn scope<R>(&mut self, f: impl for<'scope> FnOnce(&Mutation<'scope>) -> R) -> R {
        let generation = self.generation;
        let r = self.heap.scope(|s| {
            let s: &paragc::Scope<'_, '_> = s;
            let mc = unsafe { Mutation::new(rebrand_ref(s), generation) };
            f(&mc)
        });
        self.after_enter();
        r
    }

    fn after_enter(&mut self) {
        self.stop.finish();
        #[cfg(all(target_os = "linux", feature = "crossheap"))]
        if self.shares.due(&self.heap) {
            self.heap.collect_young();
            self.generation += 1;
            self.shares.settle(&mut self.heap);
        }
        if self.stop.wants_reclaim() {
            self.serve_reclaim();
            return;
        }
        if self.heap.stats().allocated >= self.heap.collect_threshold() && self.realms.wants_full_collection() {
            self.collect();
        } else if self.heap.collect_if_needed() {
            self.generation += 1;
        }
        self.rearm_heap_limit();
    }

    /// Serve the full collections other threads asked for (see [`Termination::request_reclaim`]), outside any scope: collect, give back the buffer
    /// room left unused, then answer. An isolate that has run nothing since it last served one has made no garbage since, and answers at once.
    pub fn serve_reclaim(&mut self) {
        let Some(answers) = self.stop.take_reclaim() else { return };
        if self.ran {
            self.stop.take_collect();
            self.collect();
            self.ran = false;
            let used = self.heap_used();
            if let Some(limit) = &self.heap_limit {
                limit.collected_at.set(used);
            }
            self.rearm_heap_limit();
        }
        if let Some(limit) = &self.heap_limit {
            limit.settle(self.heap.external(), true);
        }
        for answer in answers {
            answer();
        }
    }

    /// The bytes the heap's objects take, in it and outside (buffers), garbage not yet collected included. Free space between them is not counted: how much
    /// there is depends on when collections could run.
    pub fn heap_used(&self) -> usize {
        self.heap.effective()
    }

    /// The storage units the heap holds, and what its objects take of them.
    pub fn su_current(&self) -> SuUsage {
        self.heap.su_current()
    }

    /// Limit the heap to `limit` bytes, counting the bytes buffers own outside it (unless [`Isolate::set_heap_room`] gives them room of their own). Past the
    /// limit the isolate collects at its next safe point and, still over, asks `callback` (which may raise the limit) and else stops. A buffer that would take
    /// the heap past the limit is first judged when it is made, and refused with a `RangeError`.
    pub fn set_heap_limit(&mut self, limit: Option<NonZeroUsize>, callback: Option<HeapLimitCallback<'p>>, interrupt: impl Fn() + Send + Sync + 'p) {
        let used = self.heap_used();
        let old = self.heap_limit.take();
        let room = old.as_ref().filter(|_| limit.is_some()).map_or(0, |old| old.room.replace(0));
        let rooms = old.map_or_else(
            || self.heap_room.take(),
            |old| {
                old.give_back();
                old.rooms.take()
            },
        );
        match limit {
            Some(l) => {
                self.heap_limit = Some(HeapLimit {
                    current: Cell::new(l.get()),
                    initial: l.get(),
                    callback: RefCell::new(callback),
                    rooms: RefCell::new(rooms),
                    room: Cell::new(room),
                    collected_at: Cell::new(used),
                    pending: Cell::new(false),
                    stopped: Cell::new(false),
                });
            }
            None => self.heap_room = rooms,
        }
        let external = self.heap.external();
        if let Some(limit) = &self.heap_limit {
            limit.admits(external, external, 0);
        }
        match &self.heap_limit {
            Some(limit) => {
                let trigger = SuTrigger { measure: SuMeasure::Effective, edge: SuEdge::Rising };
                self.heap.watch_su(LIMIT_WATCH, trigger, &[HeapLimit::level(limit.bound(external))], move |_| interrupt());
            }
            None => _ = self.heap.unwatch_su(LIMIT_WATCH),
        }
    }

    /// Give buffers room of their own beside the heap limit, granted by `rooms` from a budget the host keeps (see [`HeapRoomCallback`]): the limit is then
    /// left to the heap's objects. It is kept across [`Isolate::set_heap_limit`] calls. The room taken from the callback it replaces is given back to it, and
    /// `rooms` is asked at once for room for the buffers the heap holds.
    pub fn set_heap_room(&mut self, rooms: Option<HeapRoomCallback<'p>>) {
        let Some(limit) = &self.heap_limit else {
            self.heap_room = rooms;
            return;
        };
        limit.give_back();
        *limit.rooms.borrow_mut() = rooms;
        let external = self.heap.external();
        limit.admits(external, external, 0);
        self.heap.set_su_level(LIMIT_WATCH, 0, Some(HeapLimit::level(limit.bound(external))));
    }

    fn rearm_heap_limit(&mut self) {
        let Some((current, collected_at, stopped)) = self.heap_limit.as_ref().map(|l| (l.current(), l.collected_at.get(), l.stopped.take())) else { return };
        if stopped || self.heap_used().saturating_sub(collected_at) >= current / COLLECT_FRACTION {
            self.collect();
            let used = self.heap_used();
            if let Some(limit) = &self.heap_limit {
                limit.collected_at.set(used);
            }
        }
        let external = self.heap.external();
        if let Some(limit) = &self.heap_limit {
            limit.settle(external, false);
            self.heap.set_su_level(LIMIT_WATCH, 0, Some(HeapLimit::level(limit.bound(external))));
        }
    }

    pub fn collect(&mut self) {
        self.heap.collect();
        self.generation += 1;
    }
}

impl Drop for Isolate<'_> {
    fn drop(&mut self) {
        self.stop.close_reclaims();
    }
}
