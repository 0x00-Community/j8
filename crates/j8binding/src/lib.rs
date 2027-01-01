extern crate alloc;

mod buffer;
mod class;
mod clone;
mod convert;
mod handles;
mod module;
#[cfg(feature = "napi")]
mod napi;

pub use buffer::{ArrayBuffer, BufferRef, Shared, Transfer};
pub use class::{Class, ClassHandle, Member, Object};
pub use clone::{CloneError, Delegate, Deserializer, Plain, Serialized, Serializer, deserialize_value, serialize_value};
pub use convert::{FromJs, IntoJs, Rest, This};
#[cfg(feature = "json")]
pub use handles::Json;
pub use handles::{Bytes, Function, Promise};
pub use module::{Install, Module};
#[cfg(feature = "napi")]
pub use napi::{
    AUTO_LENGTH, Attributes, Callback, CallbackInfo, CleanupHook, Env, ExtendedErrorInfo, Finalize, Finalizer, Handle, KeyConversion, KeyFilter, KeyMode, NAPI_VERSION, NodeVersion, Opaque, Pending,
    PropertyDescriptor, RegisterFn, Status, TypeTag, TypedArrayType, ValueType,
};

#[doc(hidden)]
pub use class::Glue;
#[doc(hidden)]
pub use j8framework as frame;
pub use j8framework::{Backing, External, SharedMemory};
