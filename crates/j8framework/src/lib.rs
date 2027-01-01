#![no_std]
extern crate alloc;
// To park a thread in `Atomics.wait` and to time it
extern crate std;

extern crate self as j8framework;

mod backing;
pub mod json;
mod runtime;
mod semantics;
mod storage;
mod tasks;
mod values;

pub use backing::{Backing, External, SharedMemory, WaitResult};
pub use j8macros::heap;
pub use paragc;
pub use paragc::ExternalCharge;
pub use runtime::*;
pub use semantics::*;
pub use storage::*;
pub use tasks::{Fault, Flow, ITask, ITaskPoll, Pool, Queue, Queued, Quota, Ran, Refused, Stop, Task, TaskId, TaskQueue};
pub use values::*;
