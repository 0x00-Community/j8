//! What machine code shares with the runtime: the memory it is called with, the tags of a word, and why it leaves.

use core::mem::offset_of;

use j8framework::ValueTag;
use jellygas::Context;

pub const ARGS_WORDS: usize = 16;

const fn tag(tag: u8) -> u64 {
    0xFFF0_0000_0000_0000 | ((tag as u64 + 1) << 48)
}

pub const OBJECT_TAG: u64 = tag(ValueTag::OBJECT);
pub const CONTEXT_TAG: u64 = tag(ValueTag::CONTEXT);
/// An `i32`, as machine code passes it to machine code and gets it back: a number is a float everywhere else.
pub const INT_TAG: u64 = tag(ValueTag::NUMBER);
pub const STRING_TAG: u64 = tag(ValueTag::STRING);
pub const SYMBOL_TAG: u64 = tag(ValueTag::SYMBOL);
pub const BIGINT_TAG: u64 = tag(ValueTag::BIGINT);
pub const ACCESSOR_TAG: u64 = tag(ValueTag::ACCESSOR);

/// Where a piece of machine code is entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// With a frame of the interpreter, at its first instruction.
    Enter,
    /// With a frame of the interpreter, at the head of the loop that this instruction goes back in.
    Osr(usize),
    /// By a call, with so many arguments.
    Native(usize),
}

/// What the context machine code runs in has besides what jellygas needs.
#[repr(C)]
pub struct Shared {
    /// Not 0 when what was called has thrown.
    pub pending: u64,
    pub global: u64,
    pub script_scope: u64,
    pub object_proto: u64,
    pub string_proto: u64,
    pub chars: u64,
    pub empty: u64,
    /// The state of the globals that what is cached of them is of.
    pub epoch: u64,
    /// Not 0 when a global was not the function it was taken for.
    pub miss: u64,
    pub stack_floor: u64,
    /// The address of the [`Record`] of the innermost machine code that has one; 0 when none does. Who calls machine code sets it again afterwards.
    pub held: u64,
    pub args: [u64; ARGS_WORDS],
}

/// What machine code that calls anything has on its stack, in words: what `Shared::held` was when it was entered, the number of the place of the call it waits
/// for, and when the heap may be collected in that, the values the frame state there reads.
pub struct Record;

impl Record {
    pub const OUTER: i32 = 0;
    pub const PLACE: i32 = 8;
    /// Of the number of a place: the values are written down.
    pub const KNOWN: u64 = 1 << 63;
    pub const VALUES: i32 = 16;
    /// A state that reads more is not written down.
    pub const MOST: usize = 64;
}

impl Shared {
    pub const HELD: i32 = Self::at(offset_of!(Context<Self>, own.held));
    pub const PENDING: i32 = Self::at(offset_of!(Context<Self>, own.pending));
    pub const GLOBAL: i32 = Self::at(offset_of!(Context<Self>, own.global));
    pub const SCRIPT_SCOPE: i32 = Self::at(offset_of!(Context<Self>, own.script_scope));
    pub const OBJECT_PROTO: i32 = Self::at(offset_of!(Context<Self>, own.object_proto));
    pub const STRING_PROTO: i32 = Self::at(offset_of!(Context<Self>, own.string_proto));
    pub const CHARS: i32 = Self::at(offset_of!(Context<Self>, own.chars));
    pub const EMPTY: i32 = Self::at(offset_of!(Context<Self>, own.empty));
    pub const EPOCH: i32 = Self::at(offset_of!(Context<Self>, own.epoch));
    pub const MISS: i32 = Self::at(offset_of!(Context<Self>, own.miss));
    pub const STACK_FLOOR: i32 = Self::at(offset_of!(Context<Self>, own.stack_floor));
    pub const ARGS: i32 = Self::at(offset_of!(Context<Self>, own.args));

    #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "checked")]
    const fn at(offset: usize) -> i32 {
        assert!(offset < i32::MAX as usize);
        offset as i32
    }
}

/// Why machine code goes back to the interpreter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Reason {
    /// A number is no `i32`.
    Int = 1,
    /// Something is no number.
    Number,
    Shape,
    Func,
    Hole,
    Poll,
    Throw,
    /// Code that is not compiled comes next.
    Always,
    /// A call is not done and goes on in the interpreter. The code leaves as for `Throw`; the runtime tells them apart.
    Handed,
    Depth,
    /// The loop that was entered is over.
    Left,
    /// The heap was collected during a call, so that what machine code has in its values is where nothing is any more. It leaves as for `Throw`.
    Collected,
    /// An instruction is reached that the interpreter had not run when the code was made. It leaves as for `Always`.
    Unseen,
}

impl Reason {
    const ALL: [Self; 10] = [Self::Int, Self::Number, Self::Shape, Self::Func, Self::Hole, Self::Poll, Self::Throw, Self::Always, Self::Handed, Self::Depth];

    /// Of what is noted of a guard: all but `Left`, `Unseen` and `Collected`, which only the runtime tells from `Always` and `Throw`.
    pub fn noted(why: u32) -> Self {
        Self::ALL.into_iter().find(|&r| r as u32 == why).unwrap_or(Self::Always)
    }
}
