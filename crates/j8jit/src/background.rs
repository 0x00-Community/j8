//! Compiling away from the script: a function's graph goes to a thread of a pool and its machine code comes back when it
//! is ready, while the interpreter goes on with the function.
//!
//! The graph is built, and the code installed, on the isolate's thread: both read and write its heap and tables. What
//! lies between, by far the most of the time, needs only the graph and some addresses.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::OnceCell;
use core::num::NonZeroUsize;
use core::panic::AssertUnwindSafe;
use core::sync::atomic::{AtomicBool, Ordering, fence};
use std::thread::Thread;

use functable::{ExecBatch, Executor, MultiThreadExecutor};
use j8lockfree::{Chain, Fifo, Oneshot, Receiver, SegVec};
use jellygas::{Backend, Isa};

/// What `make` returns; `None` when it panicked, which has been printed: a function that can't be compiled is one for the interpreter, not the
/// end of the script. `make` must leave nothing half done behind.
pub fn guarded<T>(make: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(AssertUnwindSafe(make)).ok()
}

/// Whether code is generated for the architecture this is built for: it is one of those named by a feature, or none is.
pub const HOST: bool = cfg!(any(
    all(feature = "arch-x86", target_arch = "x86_64"),
    all(feature = "arch-arm", target_arch = "aarch64"),
    all(feature = "arch-riscv", target_arch = "riscv64"),
    all(not(any(feature = "arch-x86", feature = "arch-arm", feature = "arch-riscv")), any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))
));

/// What is known of the machine's instructions. Putting it together takes milliseconds, which the first to compile spends; the JITs of a process, on
/// whatever threads, do that once when they are given the same ([`Jit::with_machine`](crate::Jit::with_machine)).
#[derive(Clone, Default)]
pub struct Machine(Arc<Chain<Isa>>);

impl Machine {
    /// Two threads that are first at the same time both put it together, and either will do.
    fn isa(&self) -> &Isa {
        self.0.iter().next().unwrap_or_else(|| self.0.push(Isa::default()))
    }
}

/// The compiler of a thread, made when it is needed first.
#[derive(Default)]
pub struct Compilers {
    machine: Machine,
    backend: OnceCell<Backend>,
}

impl Compilers {
    pub fn backend(&self) -> &Backend {
        self.backend.get_or_init(|| self.machine.isa().backend())
    }
}

/// Compiles one thing after another.
#[derive(Default)]
pub struct Worker {
    compiler: Compilers,
    done: usize,
}

impl Worker {
    /// After how many jobs the compiler is made anew: it keeps every constant, type and name it has seen.
    const RENEW: usize = 1000;

    /// `None` when the job panicked: a compiler, which may be left half done, is made anew.
    pub fn run<T>(&mut self, job: impl FnOnce(&Compilers) -> T) -> Option<T> {
        if self.done == Self::RENEW {
            self.renew();
        }
        self.done += 1;
        let made = guarded(|| job(&self.compiler));
        if made.is_none() {
            self.renew();
        }
        made
    }

    fn renew(&mut self) {
        *self = self.machine().clone().into();
    }

    pub fn machine(&self) -> &Machine {
        &self.compiler.machine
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

impl From<Machine> for Worker {
    fn from(machine: Machine) -> Self {
        Self { compiler: Compilers { machine, backend: OnceCell::new() }, done: 0 }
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
    pub fn start(machine: Machine) -> Option<Self> {
        let half = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let n = NonZeroUsize::new(half.clamp(1, Self::THREADS))?;
        let desk = Arc::new(Desk::default());
        let theirs = Arc::clone(&desk);
        let serve = move || {
            let desk = &*theirs;
            // Before there are several that would each do it
            machine.isa();
            let serve = |machine: Machine| move || Worker::from(machine).serve(desk);
            let mut batch = ExecBatch::new();
            for _ in 0..n.get() {
                batch.add(serve(machine.clone()), None);
            }
            MultiThreadExecutor::from(n).execute(batch);
        };
        std::thread::Builder::new().name("j8jit".into()).stack_size(Self::STACK).spawn(serve).ok()?;
        Some(Self(desk))
    }

    /// Has `job` run; `None` when no thread is left to.
    pub fn submit<T: Send + 'static>(&self, job: impl FnOnce(&Compilers) -> T + Send + 'static) -> Option<Answer<T>> {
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
