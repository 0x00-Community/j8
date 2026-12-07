//! j8's JIT: machine code stitched from stencils that mliruno compiles once.
//!
//! On branch `0.7` (Discussion #153) only WebAssembly is built: `wasm` compiles the new instruction set's raw tier.
//! The JavaScript JIT (`js.rs`, `build.rs`, `ir.rs`, `opt.rs`, `cfg.rs`, `codegen.rs`, `stitch.rs`, `runtime.rs`,
//! `helper.rs`) still reads the V8 bytecode and is not built until it is ported.

extern crate alloc;

mod aarch64;
mod arena;
mod asm;
mod compile;
mod live;
mod stencil;
mod wasm;
mod x86_64;

pub use aarch64::AArch64Emit;
pub use compile::{Backend, CompileError, Compiler, MachineCode};
pub use wasm::WasmJit;
pub use x86_64::{X86_64Code, X86_64Emit, X86_64Reloc};
