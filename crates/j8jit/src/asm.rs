pub type R = u8;

pub const RAX: R = 0;
pub const RCX: R = 1;
pub const RDX: R = 2;
pub const RBX: R = 3;
#[cfg(any(windows, not(target_arch = "aarch64")))]
pub const RSP: R = 4;
pub const RBP: R = 5;
pub const RSI: R = 6;
pub const RDI: R = 7;
pub const R8: R = 8;
pub const R9: R = 9;
#[cfg(windows)]
pub const R11: R = 11;
pub const R12: R = 12;
pub const R13: R = 13;
pub const R14: R = 14;
pub const R15: R = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cc {
    #[cfg(windows)]
    Ae = 3,
    #[cfg(windows)]
    E = 4,
    Ne = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alu {
    #[cfg(windows)]
    Add = 0,
    Or = 1,
    #[cfg(all(windows, target_arch = "aarch64"))]
    And = 4,
    #[cfg(any(windows, not(target_arch = "aarch64")))]
    Sub = 5,
    #[cfg(any(windows, target_arch = "aarch64"))]
    Cmp = 7,
}

pub type Label = u32;

pub const SAVED: [R; 5] = [RBX, R12, R13, R14, R15];

pub const SAVED_END: i32 = -40;

#[cfg(not(target_arch = "aarch64"))]
mod x64;
#[cfg(not(target_arch = "aarch64"))]
pub use x64::Asm;

#[cfg(target_arch = "aarch64")]
mod a64;
#[cfg(target_arch = "aarch64")]
pub use a64::Asm;
