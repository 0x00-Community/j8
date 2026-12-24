extern crate alloc;

mod class_info;
mod completion;
mod emit;
mod eval;
mod flavor;
mod js;
mod layout;
mod names;
mod nesting;
mod redeclare;
mod scope;
mod wasm;

pub use eval::EvalCaller;
pub use js::{Compile, DebugInfo, compile_direct_unit};
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
