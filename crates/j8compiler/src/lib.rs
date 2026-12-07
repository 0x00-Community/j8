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
#[allow(dead_code, reason = "the new-ISA compiler replaces `compiler` on branch 0.7; nothing calls it yet")]
mod next;
mod scope;
mod wasm;

pub use compiler::{Compile, DebugInfo, compile_direct_with_caller, compile_direct_with_parameters};
pub use eval::EvalCaller;
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
