//! The convention machine code calls and is called by: that of System V on x86-64 whatever the platform's own is, as only that is generated, and the
//! platform's own elsewhere.

#[cfg(all(windows, target_arch = "x86_64"))]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "sysv64" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "sysv64" fn($($p),*) -> $ret };
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
macro_rules! sysv {
    ($(#[$m:meta])* $v:vis fn $name:ident($($p:tt)*) $(-> $ret:ty)? $body:block) => { $(#[$m])* $v extern "C" fn $name($($p)*) $(-> $ret)? $body };
    (unsafe fn($($p:ty),* $(,)?) -> $ret:ty) => { unsafe extern "C" fn($($p),*) -> $ret };
}

pub(crate) use sysv;
