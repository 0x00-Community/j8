//! What compiling a JavaScript function gives besides its code: where it leaves for the interpreter and what it calls.

use alloc::vec::Vec;

use j8ir::{Fs, Helper, V};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Int,
    Number,
    Shape,
    Func,
    Hole,
    Poll,
    Throw,
    /// Code that is not compiled comes next.
    Always,
    /// The loop that was entered is over.
    Left,
    /// A call is not done and goes on in the interpreter. The code leaves as for `Throw`; the runtime tells them apart.
    Handed,
    Depth,
}

pub struct Exit {
    pub fs: Fs,
    pub reason: Reason,
    pub op: V,
    pub hint: Option<Fs>,
}

pub const RETURNED: i64 = 0;
pub const RESUMED: i64 = 1;
pub const THREW: i64 = 2;

#[derive(Default)]
pub struct Generated {
    pub bytes: Vec<u8>,
    pub exits: Vec<Exit>,
    /// For each exit, the word of `Shared::buf` each value of its frame state is in.
    pub values: Vec<Vec<(V, u32)>>,
    /// The helper calls, and how many operands each has.
    pub calls: Vec<Helper>,
    pub arity: Vec<usize>,
}
