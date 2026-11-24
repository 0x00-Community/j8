extern crate alloc;

mod builder;
mod compiler;
mod expr;
mod scope;
mod wasm;

pub use compiler::{Compile, DebugInfo};
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
