extern crate alloc;

mod builder;
mod class_info;
mod completion;
#[allow(dead_code, reason = "the new-ISA compiler is being written on top of it (branch 0.7)")]
mod emit;
mod compiler;
mod eval;
mod expr;
mod flavor;
mod layout;
mod next;
mod scope;
mod wasm;

pub use compiler::{Compile, DebugInfo, compile_direct_with_caller, compile_direct_with_parameters};
pub use eval::EvalCaller;
pub use next::compile_direct_unit;
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
