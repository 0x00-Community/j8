extern crate alloc;

extern crate self as j8framework;

mod backing;
mod bigint;
mod class;
mod context;
mod dispose;
mod engine;
mod error;
mod evaluation;
mod gc;
mod handle;
mod isolate;
pub mod json;
mod layout;
mod lazy;
mod limits;
mod module;
mod object;
mod ops;
mod parallel;
mod platform;
mod private;
mod profiler;
mod promise;
mod property;
mod proxy;
pub mod rounding;
mod scope;
mod shape;
mod shown;
mod stack;
mod store;
mod terminate;
mod text;
mod typed;
mod value;
mod weak;

pub use backing::{Backing, External, SharedMemory, WaitResult};
pub use bigint::Numeric;
pub use context::{Context, FastBuiltin, FastCall, FastOut, FastTable, Intrinsics, RegExpCompiled, RegExpLast, RegExpLiteral, RegExpLiteralEntry, RegExpPristine, WellKnown};
pub use dispose::{Disposal, DisposeStack, Resource};
pub use engine::{ScriptKind, Source};
pub use error::Error;
pub use gc::{
    Brand, CellExt, CellMut, CellRef, Collect, Cow, Erased, GcCell, GcQueue, GcScope, Handle, HandleSlot, Heap, IsoCell, Mutable, Mutation, ScopeGlobal, ScopeLocal, Slot as GcSlot, Static, Tlab,
    Trace, Tracer, ValueCell, Weak, WordSlot, erase, gc_from_raw, rebrand, rebrand_ref,
};
pub use handle::{ContextBrand, ValueBrand};
pub(crate) use isolate::HeapLimit;
pub use isolate::{CreateParams, HeapLimitCallback, HeapRoomCallback, Isolate, Parked};
#[cfg(all(target_os = "linux", feature = "crossheap"))]
pub use isolate::{ErasedBrand, Shares};
pub use j8macros::heap;
pub use j8taskqueue::Quota;
pub use layout::Layout;
pub use lazy::Lazy;
pub use limits::{Charge, ExternalMemory, Limits};
pub use module::{Evaluation, ImportEntry, ImportName, MODULE_TYPE_ATTRIBUTE, ModuleInfo, ModuleKind, ModuleRecord, ModuleRequest, ModuleStatus, Resolution, ResolvedBinding};
pub use object::{
    Accessor, ArgumentsMap, BigIntData, Bound, BufferData, Capability, Closure, ClosureFn, Code, Collection, ContextKind, ContextName, ContextShape, Coroutine, CoroutineState, ElementKind, Env, Few,
    Forward, FunctionInfo, HelperKind, HelperState, HiddenSurrogates, Host, HostData, HostHook, HostObject, HostReaction, IterKind, IteratorHelper, IteratorState, Job, Joint, JointIterator,
    JointMode, JsBigInt, JsEnv, JsObject, JsStr, JsString, JsSymbol, MapKey, Native, NativeClosure, NativeFn, ObjMut, ObjRef, Object, ObjectData, ObjectKind, ObjectState, Pieces, Property, ProxyData,
    Reaction, RegExpData, RegExpShared, Request, Settled, Settlement, ShapeId, Shift, Slot, SmallStr, Suspended, SymbolData, Units, ViewData, Waiting,
};
pub use ops::{BinaryOp, CompareOp, ErrorKind, Hint, IterRecord, Numbers, UnaryOp, number_text};
pub use paragc;
pub use parallel::Par;
pub use platform::Pool;
pub use platform::{AsyncJob, ModuleFingerprint, ModuleLoad, ModuleLookup, Platform, Settle, Task, TimerRequest, Timers, TypedModuleLookup};
pub use profiler::{Counter, FuncId, Profiler};
pub use property::{Descriptor, Integrity, Key, PropertyKey};
pub use scope::{Callback, CallbackRun, CodeKind, Invoke, Kept, Resume, Scope, Step, Visiting};
pub use shape::{Attrs, Dict, Props, Shape, ShapeBrand, ShapeKey, ShapeRef};
pub use stack::{CallSite, Captured};
pub use store::{ElementRun, Store, StorePath, ValueArray, indexed_stamp_addr};
pub use terminate::{IsolateHandle, Termination};
pub use typed::{Element, canonical_numeric, f16_to_f64, f64_to_f16};
pub use value::{Value, ValueBits, ValueKind, ValueTag};
pub use weak::{ObjectBrand, RegistryCell, SymbolBrand, WeakState, WeakTable, WeakTarget};
