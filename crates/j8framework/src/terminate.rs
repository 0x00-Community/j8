use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use core::task::Waker;
use std::sync::Mutex;

use crate::backing::waiters::BlockedWait;

/// Run once a full collection asked for from another thread has run (see [`Termination::request_reclaim`]); dropped unrun when the isolate goes away
/// first.
pub type Answer = Box<dyn FnOnce() + Send>;

/// Called when a termination is asked for while the isolate's thread waits on something of the host's (see [`IsolateHandle::waiting`]).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Reclaims {
    answers: Vec<Answer>,
    closed: bool,
}

#[derive(Default)]
struct Wakes {
    next: u64,
    wakes: Vec<(u64, Wake)>,
}

impl core::fmt::Debug for Reclaims {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Reclaims").field("answers", &self.answers.len()).field("closed", &self.closed).finish()
    }
}

impl core::fmt::Debug for Wakes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Wakes").field("next", &self.next).field("wakes", &self.wakes.len()).finish()
    }
}

#[derive(Debug, Default)]
pub struct Termination {
    state: AtomicU8,
    full: AtomicBool,
    blocked: Mutex<Option<BlockedWait>>,
    reclaims: Mutex<Reclaims>,
    wakes: Mutex<Wakes>,
    exited: Mutex<Option<Waker>>,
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
const RECLAIM: u8 = 16;
const EXIT: u8 = 32;

/// The state once a termination is over: none is asked for, unless the agent has exited, which asks for the next one at once.
fn rearmed(s: u8) -> u8 {
    if s & EXIT == 0 { s & !TERMINATE } else { s & !TERMINATE | REQUESTED }
}

impl Termination {
    pub(crate) fn blocked_wait(&self, wait: BlockedWait) -> Blocked<'_> {
        let old = self.blocked.lock().expect("blocked waiter is unpoisoned").replace(wait);
        debug_assert!(old.is_none(), "an agent can only block once");
        Blocked(self)
    }

    pub fn request(&self) {
        if self.state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == 0).then_some(s | REQUESTED)).is_ok() {
            let blocked = self.blocked.lock().expect("blocked waiter is unpoisoned").clone();
            if let Some(wait) = blocked {
                wait.wake();
            }
            let wakes: Vec<Wake> = self.wakes.lock().expect("host waits are unpoisoned").wakes.iter().map(|(_, wake)| Arc::clone(wake)).collect();
            for wake in wakes {
                wake();
            }
        }
    }

    pub fn cancel(&self) {
        let _ = self.state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| Some(rearmed(s)));
    }

    /// The agent exits, as `process.exit` does: what runs unwinds, whatever runs on it later unwinds too, and its event
    /// loop stops waiting for work still out (timers, host jobs) and returns at once.
    pub fn exit(&self) {
        self.state.fetch_or(EXIT, Ordering::SeqCst);
        self.request();
        let waker = self.exited.lock().expect("exit waker is unpoisoned").clone();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub fn has_exited(&self) -> bool {
        self.state.load(Ordering::Acquire) & EXIT != 0
    }

    /// Wake `waker` when the agent exits, at once when it already has.
    pub fn on_exit(&self, waker: Waker) {
        *self.exited.lock().expect("exit waker is unpoisoned") = Some(waker.clone());
        if self.has_exited() {
            waker.wake();
        }
    }

    pub fn is_set(&self) -> bool {
        self.state.load(Ordering::Relaxed) & !RECLAIM != 0
    }

    pub fn is_terminating(&self) -> bool {
        self.state.load(Ordering::Relaxed) & TERMINATE != 0
    }

    /// A collection or a termination is waiting: what a native call may have made due. An interrupt is not: it is
    /// served at the next back edge or call, as it would be without the native call.
    pub fn is_urgent(&self) -> bool {
        self.state.load(Ordering::Relaxed) & !(RECLAIM | INTERRUPT) != 0
    }

    pub fn observe(&self) -> bool {
        if !self.is_set() {
            return false;
        }
        let _ = self.state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == REQUESTED).then_some(s & !TERMINATE | UNWINDING));
        self.is_terminating()
    }

    pub fn finish(&self) {
        let _ = self.state.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |s| (s & TERMINATE == UNWINDING).then_some(rearmed(s)));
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

    /// Ask, from any thread, for a full collection at the isolate's next safe point, run as soon as running code reaches one and, for an isolate
    /// with an event loop, also when that loop is idle (see `Reclaimer`). `answer` runs on the isolate's thread once the collection has run and
    /// the buffer room it left unused has been given back. Returns false, dropping `answer` at once, when the isolate is gone.
    pub fn request_reclaim(&self, answer: Answer) -> bool {
        let mut reclaims = self.reclaims.lock().expect("reclaims are unpoisoned");
        if reclaims.closed {
            drop(reclaims);
            drop(answer);
            return false;
        }
        reclaims.answers.push(answer);
        self.state.fetch_or(COLLECT | RECLAIM, Ordering::SeqCst);
        true
    }

    pub fn wants_reclaim(&self) -> bool {
        self.state.load(Ordering::Relaxed) & RECLAIM != 0
    }

    /// The answers to the full collections asked for so far, when any was: the caller runs the collection and then the answers.
    pub fn take_reclaim(&self) -> Option<Vec<Answer>> {
        let mut reclaims = self.reclaims.lock().expect("reclaims are unpoisoned");
        if self.state.fetch_and(!RECLAIM, Ordering::SeqCst) & RECLAIM == 0 {
            return None;
        }
        Some(core::mem::take(&mut reclaims.answers))
    }

    /// The isolate is going away: drop the answers waiting for a collection, and every one asked for from now on.
    pub fn close_reclaims(&self) {
        let mut reclaims = self.reclaims.lock().expect("reclaims are unpoisoned");
        reclaims.closed = true;
        self.state.fetch_and(!RECLAIM, Ordering::SeqCst);
        let answers = core::mem::take(&mut reclaims.answers);
        drop(reclaims);
        drop(answers);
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

    /// End the agent for good (see [`Termination::exit`]).
    pub fn exit(&self) {
        self.0.exit();
    }

    pub fn has_exited(&self) -> bool {
        self.0.has_exited()
    }

    /// Run `wait`, a wait of the host's on the isolate's own thread (in a heap callback), so that a termination asked for meanwhile calls `wake` to
    /// cut it short; `wait` checks [`IsolateHandle::is_terminating`] when woken.
    pub fn waiting<R>(&self, wake: Wake, wait: impl FnOnce() -> R) -> R {
        let id = {
            let mut wakes = self.0.wakes.lock().expect("host waits are unpoisoned");
            let id = wakes.next;
            wakes.next += 1;
            wakes.wakes.push((id, wake));
            id
        };
        let r = wait();
        self.0.wakes.lock().expect("host waits are unpoisoned").wakes.retain(|(at, _)| *at != id);
        r
    }
}
