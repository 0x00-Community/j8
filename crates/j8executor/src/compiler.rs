//! JavaScript and WebAssembly to bytecode: every source goes through here before it runs.

mod class_info;
mod completion;
mod emit;
mod eval;
mod flavor;
mod js;
mod layout;
mod lazy;
mod names;
mod nesting;
mod redeclare;
mod scope;
mod wasm;
mod wording;

pub(crate) use eval::EvalCaller;
pub(crate) use js::compile_direct_unit;
pub use js::{Compile, DebugInfo};
pub(crate) use lazy::{Deferred, Program};
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
pub(crate) use wording::{Wanted, Worded, wording};
