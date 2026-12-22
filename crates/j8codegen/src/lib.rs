//! Machine code: from the graph of `j8ir`, or from an `llvm.func` module, through mliruno; and the memory it lies in. No other crate of j8 knows
//! registers, instructions or mliruno.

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

#[cfg(target_arch = "aarch64")]
mod aarch64;
mod arena;
mod asm;
mod codegen;
mod compile;
mod live;
mod native;
mod stencil;
mod stitch;
mod x86_64;

pub use arena::{Arena, Trampolines};
pub use codegen::*;
pub use compile::Compiler;
pub use native::{Backend as NativeBackend, Native};
pub use stitch::{Stitch, Table};
pub use x86_64::{X86_64Code, X86_64Emit, X86_64Reloc};
