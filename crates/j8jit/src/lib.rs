//! j8's JIT: machine code stitched from stencils that mliruno compiles once.
//!
//! JS functions (`js`) are compiled from the instruction set of Discussion #153 and its feedback into a graph
//! (`build`, `ir`, `opt`); WebAssembly functions (`wasm`) from its raw tier.

extern crate alloc;

#[cfg(all(windows, target_arch = "x86_64"))]
#[macro_export]
#[doc(hidden)]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "sysv64" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "sysv64" fn($($p),*) -> $ret };
    (fn($($p:ty),* $(,)?) -> $ret:ty) => { extern "sysv64" fn($($p),*) -> $ret };
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
#[macro_export]
#[doc(hidden)]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "C" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "C" fn($($p),*) -> $ret };
    (fn($($p:ty),* $(,)?) -> $ret:ty) => { extern "C" fn($($p),*) -> $ret };
}

mod aarch64;
mod arena;
mod asm;
mod build;
mod cfg;
mod codegen;
mod compile;
mod helper;
mod ir;
mod js;
mod live;
mod native;
mod opt;
mod runtime;
mod stencil;
mod stitch;
mod wasm;
mod x86_64;

pub use aarch64::AArch64Emit;
pub use build::Kind;
pub use compile::{Backend, CompileError, Compiler, MachineCode};
pub use helper::Helper as NumberHelper;
pub use js::Jit;
pub use wasm::WasmJit;
pub use x86_64::{X86_64Code, X86_64Emit, X86_64Reloc};
