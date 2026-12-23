//! Compiling away from the script: a function's graph goes to a thread of a pool and its machine code comes back when it
//! is ready, while the interpreter goes on with the function.
//!
//! The graph is built, and the code installed, on the isolate's thread: both read and write its heap and tables. What
//! lies between, by far the most of the time, needs only the graph and some addresses.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::num::NonZeroUsize;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicBool, Ordering, fence};
use std::thread::Thread;

use functable::{Executor, MultiThreadExecutor};
use j8codegen::{Isa, NativeBackend};
use j8lockfree::{Fifo, Oneshot, Receiver, SegVec};

/// What `make` returns; `None` when it panicked, which has been printed: a function that can't be compiled is one for the interpreter, not the
/// end of the script. `make` must leave nothing half done behind.
pub fn guarded<T>(make: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(AssertUnwindSafe(make)).ok()
}

/// Compiles one thing after another.
#[derive(Default)]
pub struct Worker {
    isa: Option<Isa>,
    backend: Option<NativeBackend>,
    done: usize,
}

impl From<Isa> for Worker {
    fn from(isa: Isa) -> Self {
        Self { isa: Some(isa), ..Self::default() }
    }
}

impl Worker {
    /// After how many jobs the back end is made anew: it keeps every constant, type and name it has seen.
    const RENEW: usize = 1000;

    /// `None` when the job panicked: the back end, which may be left half done, is made anew.
    pub fn run<T>(&mut self, job: impl FnOnce(&NativeBackend) -> T) -> Option<T> {
        if self.done == Self::RENEW {
            self.renew();
        }
        self.done += 1;
        let made = guarded(|| job(self.backend.get_or_insert_with(|| self.isa.get_or_insert_with(Isa::default).backend())));
        if made.is_none() {
            self.renew();
        }
        made
    }

    fn renew(&mut self) {
        self.backend = None;
        self.done = 0;
    }

    /// Runs the jobs of `desk` until it is closed and none is left; sleeps while there is none.
    fn serve(mut self, desk: &Desk) {
        desk.workers.push(std::thread::current());
        // Either this thread sees what came before it was listed, or who brought it sees this thread.
        fence(Ordering::SeqCst);
        loop {
            let closed = desk.closed.load(Ordering::Acquire);
            match desk.jobs.pop() {
                Some(job) => job(&mut self),
                None if closed => return,
                None => std::thread::park(),
            }
        }
    }
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// Where the result of a job appears: `None` when the compiler panicked.
pub type Answer<T> = Receiver<Option<T>>;

/// Where jobs lie until a thread takes them. Nothing here locks: a thread without a job sleeps, and every new job wakes the threads.
#[derive(Default)]
struct Desk {
    jobs: Fifo<Job>,
    workers: SegVec<Thread>,
    closed: AtomicBool,
}

impl Desk {
    fn wake(&self) {
        fence(Ordering::SeqCst);
        self.workers.iter().for_each(Thread::unpark);
    }
}

/// The threads that compile.
pub struct Background(Arc<Desk>);

impl Background {
    /// The most threads that compile at once.
    const THREADS: usize = 4;
    const STACK: usize = 256 << 20;

    /// Starts the threads: half of the processor's, at most `THREADS`. They end once this is dropped and
    /// the jobs are done; nobody waits for them.
    pub fn start() -> Option<Self> {
        let half = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let n = NonZeroUsize::new(half.clamp(1, Self::THREADS))?;
        let desk = Arc::new(Desk::default());
        let theirs = Arc::clone(&desk);
        let serve = move || {
            let desk = &*theirs;
            let isa = Isa::default();
            let serve = |worker: Worker| move || worker.serve(desk);
            MultiThreadExecutor::from(n).execute((0..n.get()).map(|_| serve(isa.clone().into())).collect());
        };
        std::thread::Builder::new().name("j8jit".into()).stack_size(Self::STACK).spawn(serve).ok()?;
        Some(Self(desk))
    }

    /// Has `job` run; `None` when no thread is left to.
    pub fn submit<T: Send + 'static>(&self, job: impl FnOnce(&NativeBackend) -> T + Send + 'static) -> Option<Answer<T>> {
        // The threads hold the desk as long as one of them is there.
        if Arc::strong_count(&self.0) == 1 {
            return None;
        }
        let (send, answer) = Oneshot::new();
        let job: Job = Box::new(move |worker| send.send(worker.run(job)));
        self.0.jobs.push(job);
        self.0.wake();
        Some(answer)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
        self.0.wake();
    }
}

#[cfg(test)]
#[path = "../tests/unit/background.rs"]
mod tests;
