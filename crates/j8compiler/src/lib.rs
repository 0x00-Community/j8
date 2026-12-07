extern crate alloc;

mod class_info;
mod completion;
#[allow(dead_code, reason = "the new-ISA compiler is being written on top of it (branch 0.7)")]
mod emit;
mod eval;
mod flavor;
mod layout;
mod next;
mod scope;
mod wasm;

pub use eval::EvalCaller;
pub use next::{Compile, DebugInfo, compile_direct_unit};
pub use wasm::{CompileWasm, WasmError, WasmErrorKind};
