extern crate alloc;

mod builder;
mod compiler;
mod expr;
mod scope;
mod wasm;

pub use compiler::{Compile, DebugInfo, compile_direct_with_parameters};
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
