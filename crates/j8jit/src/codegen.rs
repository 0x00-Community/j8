//! What a compiled function hands back to the scheduler: its code, relocations and exits. The code
//! itself only comes from stitching mliruno-compiled stencils (`stitch.rs`).

use alloc::vec::Vec;

use crate::ir::{Helper, Fs, V};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Int,
    Number,
    Shape,
    Func,
    Hole,
    Poll,
    Throw,
    Always,
    Depth,
}

pub struct Exit {
    pub fs: Fs,
    pub reason: Reason,
    pub op: u32,
    pub hint: Option<Fs>,
}

pub const RETURNED: i64 = 0;
pub const RESUMED: i64 = 1;
pub const THREW: i64 = 2;

#[derive(Clone, Copy, Debug)]
pub enum Sym {
    Deopt,
    Poll,
    Helper,
    Target(u32),
}

pub struct Generated {
    pub bytes: Vec<u8>,
    pub relocs: Vec<(usize, Sym)>,
    pub exits: Vec<Exit>,
    pub values: Vec<Vec<(V, u32)>>,
    pub calls: Vec<Helper>,
    pub arity: Vec<usize>,
}
