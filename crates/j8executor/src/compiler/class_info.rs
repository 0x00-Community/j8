//! What the code in a class needs to know of it.

use alloc::boxed::Box;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Private {
    Field,
    Method { statik: bool },
    Accessor { statik: bool, get: bool, set: bool },
}

pub struct ClassInfo {
    pub privates: Vec<(Box<str>, Private)>,
    /// Where it begins in the script, which its brands are named after.
    pub start: u32,
    pub brand: bool,
    pub fields: bool,
}
