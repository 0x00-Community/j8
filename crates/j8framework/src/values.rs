//! JS values: the NaN-boxed word, strings and objects.

mod buffer;
mod collection;
mod coroutine;
mod dispose;
mod env;
mod function;
mod host;
mod iterator;
mod object;
mod primitive;
mod property;
mod text;
mod value;

pub(crate) use buffer::Window;
pub use buffer::{ArgumentsMap, BufferData, ElementKind, ViewData};
pub use collection::{Collection, MapKey, Shift};
pub use coroutine::{Capability, Coroutine, CoroutineState, HostHook, HostReaction, Job, Reaction, Request, Settled, Settlement, Suspended, Waiting};
pub use dispose::{Disposal, DisposeStack, Resource};
pub use env::{ContextKind, ContextName, ContextShape, Env, JsEnv, ShapeId};
pub use function::{Bound, BoundName, Closure, ClosureFn, Code, Forward, FunctionInfo, Native, NativeClosure, NativeFn};
pub use host::{Host, HostData, HostObject};
pub use iterator::{HelperKind, HelperState, IterKind, IteratorHelper, IteratorState, Joint, JointIterator, JointMode};
pub(crate) use object::TypedView;
pub use object::{Few, JsObject, ObjMut, ObjRef, Object, ObjectData, ObjectKind, ObjectState, ProxyData, RegExpShared};
pub use primitive::{BigIntData, JsBigInt, JsString, JsSymbol, PrivateKey, RegExpData, SymbolData};
pub use property::{Accessor, Property, Slot};
pub use text::{HiddenSurrogates, JsStr, MAX_STRING_LENGTH, Pieces, SmallStr, StringTooLong, TextBuilder, Units};
pub use value::{Value, ValueBits, ValueKind, ValueTag};
