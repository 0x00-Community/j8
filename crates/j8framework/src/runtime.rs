//! Isolates, contexts and what the embedder and the executor give them.

mod context;
mod engine;
mod error;
mod isolate;
mod parallel;
mod platform;
mod profiler;
mod realm;
mod scope;
mod stack;
mod terminate;

pub(crate) use context::Checkpoint;
pub use context::{
    Agent, Context, FastBuiltin, FastCall, FastInline, FastOut, FastTable, Intrinsics, RegExpCompiled, RegExpLast, RegExpLiteral, RegExpLiteralEntry, RegExpPristine, Rejection, WellKnown,
};
pub use engine::{ScriptKind, Source};
pub use error::Error;
pub(crate) use isolate::HeapLimit;
pub use isolate::{CreateParams, HeapLimitCallback, HeapRoomCallback, Isolate, Parked};
pub use parallel::Par;
pub use platform::{AsyncJob, ModuleFingerprint, ModuleLoad, ModuleLookup, Platform, Settle, TimerRequest, Timers, TypedModuleLookup};
pub use profiler::{Counter, FuncId, Profiler};
pub use realm::NO_REALM;
pub(crate) use realm::Realms;
pub use scope::{Callback, CallbackRun, CodeKind, Invoke, Kept, Repeated, Resume, Scope, Step, Visiting};
pub use stack::{CallSite, Captured};
pub use terminate::{Answer, IsolateHandle, Termination, Wake};
