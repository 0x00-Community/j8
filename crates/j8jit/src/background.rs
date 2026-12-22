//! Compiling away from the script: a function's graph goes to a thread of a pool and its machine code comes back when it
//! is ready, while the interpreter goes on with the function.
//!
//! The graph is built, and the code installed, on the isolate's thread: both read and write its heap and tables. What
//! lies between, by far the most of the time, needs only the graph and some addresses.

use alloc::string::String;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use std::sync::Mutex;
use std::sync::mpsc;

use functable::Executor;
use j8codegen::{Generated, Host, NativeBackend};
use j8ir::{Graph, Kind};
use j8lockfree::Oneshot;
use moremath::ThreadMulti;

use crate::runtime;

/// A graph to compile and what its code is compiled against.
pub struct Job {
    pub graph: Graph,
    pub kind: Kind,
    /// The number of the code: its exits and helper calls are numbered in it (`Code::number`).
    pub code: u32,
    pub globals: Vec<u64>,
    pub targets: Vec<u64>,
}

/// A compiled graph.
pub struct Made {
    pub graph: Graph,
    pub code: Result<Generated, String>,
}

/// Compiles jobs one after another.
#[derive(Default)]
pub struct Worker {
    backend: Option<NativeBackend>,
    made: usize,
}

impl Worker {
    /// After how many jobs the back end is made anew: it keeps every constant, type and name it has seen.
    const RENEW: usize = 1000;

    pub fn compile(&mut self, job: Job) -> Made {
        if self.made == Self::RENEW {
            *self = Self::default();
        }
        self.made += 1;
        let first = u64::from(job.code) << u32::BITS;
        let host = Host {
            kind: job.kind,
            deopt: runtime::j8_deopt as *const () as usize as u64,
            poll: runtime::j8_poll as *const () as usize as u64,
            helper: runtime::j8_helper as *const () as usize as u64,
            enter: runtime::j8_enter as *const () as usize as u64,
            globals: &job.globals,
            targets: &job.targets,
            first,
        };
        let code = self.backend.get_or_insert_with(NativeBackend::default).js(&job.graph, &host);
        Made { graph: job.graph, code }
    }

    /// Compiles what `jobs` gives until nobody can send any more.
    fn serve(mut self, jobs: &Mutex<mpsc::Receiver<Request>>) {
        loop {
            let Ok(next) = jobs.lock().map(|j| j.recv()) else { return };
            let Ok((job, answer)) = next else { return };
            let made = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| self.compile(job))).unwrap_or_else(|_| {
                self = Self::default();
                Made { graph: Graph::default(), code: Err("the compiler panicked".into()) }
            });
            answer.send(made);
        }
    }
}

/// Where the code of a job appears.
pub type Answer = j8lockfree::Receiver<Made>;

type Request = (Job, j8lockfree::Sender<Made>);

/// The threads that compile.
pub struct Background(mpsc::Sender<Request>);

impl Background {
    /// The most threads that compile at once.
    const THREADS: usize = 4;
    const STACK: usize = 256 << 20;

    /// Starts the threads: half of the processor's, at most `THREADS`. They end once this is dropped, each after the job it
    /// is at; nobody waits for them.
    pub fn start() -> Option<Self> {
        let half = std::thread::available_parallelism().map_or(1, |n| n.get() / 2);
        let n = NonZeroUsize::new(half.clamp(1, Self::THREADS))?;
        let (send, receive) = mpsc::channel::<Request>();
        let serve = move || {
            let jobs = Mutex::new(receive);
            ThreadMulti::from(n).execute((0..n.get()).map(|_| || Worker::default().serve(&jobs)).collect());
        };
        std::thread::Builder::new().name("j8jit".into()).stack_size(Self::STACK).spawn(serve).ok()?;
        Some(Self(send))
    }

    /// Has `job` compiled; `None` when no thread is left to.
    pub fn submit(&self, job: Job) -> Option<Answer> {
        let (send, answer) = Oneshot::new();
        self.0.send((job, send)).ok()?;
        Some(answer)
    }
}
