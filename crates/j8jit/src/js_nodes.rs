//! What JavaScript has besides the operations of the engine: speculation on values and objects, and calls of the runtime; and the engine's operations
//! that stand for them in machine code.
//!
//! A `Rep::Word` is a JavaScript value, a `Rep::I64` in a register the address of an object, and a context always a word. An operand can be of any type
//! a register has; what needs a word boxes it where that is needed.

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;

use j8framework::paragc::WORD_POINTER_MIN;
use j8framework::{BinaryOp, CompareOp, ElementKind, FastOut, FuncId, Layout, ShapeId, ShapeKey, UnaryOp, Value, ValueBits};
use jellygas::{Access, Binary, Compare, Convert, Effect, Fs, Graph, Language, Memory, Miss, Node, Op, Rep, V};

mod typed;
mod ways;
mod words;

pub use ways::{Spot, Way, Ways};

use crate::js_source::REGISTER_ARGS;
use crate::shared::{ACCESSOR_TAG, ARGS_WORDS, CONTEXT_TAG, INT_TAG, OBJECT_TAG, Reason, Record, STRING_TAG, SYMBOL_TAG, Shared};

#[derive(Debug)]
pub struct Js;

impl Language for Js {
    type Node = JsNode;
    type Func = Func;
    type Object = Made;
    type Assumption = Infallible;
}

/// What an object is that is not made yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Made {
    /// An ordinary object of a shape: its prototype and its properties.
    Shape(Option<ShapeKey>),
    /// An array of these elements.
    Array,
    /// An iterator of the first, an array, at the index that is the second.
    Iterator,
    /// The `next` of such.
    Next,
}

/// A function as a frame has it. Behind its registers a frame has `new.target` and the constructed `this`, and then the arguments behind the parameters, when
/// it makes an array of them.
#[derive(Clone, Copy, Debug)]
pub struct Func {
    pub id: FuncId,
    /// How many arguments it was called with; `None` when the frame of the interpreter knows.
    pub argc: Option<u32>,
    pub construct: bool,
    /// How many arguments behind the parameters the frame has.
    pub rest: usize,
}

/// However it was called.
impl PartialEq for Func {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

/// What a named store does: `DefineNamed`, or an assignment in strict or sloppy code (the instruction decides, not the
/// function: a class body inside sloppy code is strict).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    Define,
    Strict,
    Sloppy,
}

/// Whether a keyed access is of an element an array has, which machine code looks for itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Element {
    /// It has not run yet: machine code looks, and records what else it meets.
    Unknown,
    Seen,
    /// Of a typed array of this kind.
    Typed(ElementKind),
    Never,
}

/// What the runtime does for machine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Helper {
    Call,
    Construct,
    /// The name constant and the instruction, whose cache serves the load.
    GetNamed(FuncId, u32, u32),
    /// The same when it runs no code of the script, else a miss.
    PeekNamed(FuncId, u32, u32),
    SetNamed(FuncId, u32, u32, Store),
    CreateClosure(FuncId, u32),
    CreateContext(ShapeId, u32),
    ObjectLiteral(FuncId, u32),
    RegExpLiteral(FuncId, u32, u32),
    ArrayLiteral(FuncId, u32),
    EmptyArray,
    /// The value under a private name, by the instruction at a pc of a function.
    GetPrivate(FuncId, u32),
    /// Whether an object has a private name, by the instruction at a pc of a function.
    HasPrivate(FuncId, u32),
    /// Stores the value under a private name, or defines it, by the instruction at a pc of a function.
    SetPrivate(FuncId, u32, bool),
    /// Defines what a literal or a class has under a key worked out; whether a function takes its name from it.
    DefineKeyed(bool),
    Constant(FuncId, u32),
    ModF,
    ToBoolean,
    /// Global load by the instruction at a pc of a function, inside `typeof` or not.
    LoadGlobal(FuncId, u32, bool),
    /// Global store by the instruction at a pc of a function.
    StoreGlobal(FuncId, u32),
    /// Fills the cache of a global, by its number.
    GlobalProbe(u32),
    Binary(BinaryOp),
    Concat,
    Compare(CompareOp),
    StrictEquals,
    /// An object of a shape, from its prototype and its properties.
    Alloc(Option<ShapeKey>),
    Direct(u32, FastOut),
    /// Tries to do that without calling the function, which cannot run scripts or throw; says in `Shared::miss` when it has to be called.
    Fast(u32, FastOut),
    InlinePush(u32),
    /// `a[b]` at an instruction.
    GetKeyed(FuncId, u32, Element),
    /// `a[b] = c` at an instruction; whether it is strict code.
    SetKeyed(FuncId, u32, bool, Element),
    Unary(UnaryOp),
    /// `ToNumeric(a) + n` in `a`'s numeric type (`++` / `--`, also on BigInt).
    Increment(i8),
    /// `ToNumeric(a)`: a Number, or a BigInt as it is.
    ToNumeric,
    LooseEquals,
    InstanceOf,
    /// An array of these values.
    Array,
    /// An array of the arguments behind the parameters that the frame of the interpreter has.
    Rest,
    /// As `Call`, with what the last argument gives one after the other in its place.
    CallSpread,
    Iterator,
    /// The next value of a built-in iterator, of a string or else of an array; `UNINIT` when there is none.
    Next(bool),
    /// Whether going through an array gives its elements, as no script has changed that.
    PlainArrays,
    /// The same of a value, which is an array.
    PlainArray,
    /// The element of an array at an index, `UNINIT` past the end.
    Step,
    /// Makes a `Made::Iterator`, and a `Made::Next`.
    ArrayIterator,
    ArrayNext,
    /// Throws the value, again or for the first time.
    Throw(bool),
}

impl Helper {
    /// Whether no script runs in it and nothing that is known of the heap becomes wrong. It throws nothing then.
    pub fn is_quiet(self) -> bool {
        matches!(
            self,
            Self::ModF
                | Self::ToBoolean
                | Self::StrictEquals
                | Self::Alloc(_)
                | Self::CreateClosure(..)
                | Self::CreateContext(..)
                | Self::ObjectLiteral(..)
                | Self::Constant(..)
                | Self::EmptyArray
                | Self::Array
                | Self::Rest
                | Self::ArrayIterator
                | Self::ArrayNext
        )
    }

    /// Whether it calls what may be a function of the runtime that runs scripts for long, as `forEach` does.
    pub fn may_wait(self) -> bool {
        matches!(self, Self::Call | Self::CallSpread | Self::Construct | Self::Direct(..))
    }

    pub fn rep(self) -> Rep {
        match self {
            Self::ModF | Self::Direct(_, FastOut::Number) | Self::Fast(_, FastOut::Number) | Self::InlinePush(_) => Rep::F64,
            Self::ToBoolean
            | Self::Compare(_)
            | Self::StrictEquals
            | Self::LooseEquals
            | Self::InstanceOf
            | Self::HasPrivate(..)
            | Self::PlainArrays
            | Self::PlainArray
            | Self::Direct(_, FastOut::Bool)
            | Self::Fast(_, FastOut::Bool) => Rep::Bool,
            Self::Alloc(_) => Rep::I64,
            Self::SetNamed(..) | Self::SetPrivate(..) | Self::SetKeyed(..) | Self::DefineKeyed(_) | Self::StoreGlobal(..) | Self::Throw(_) => Rep::None,
            _ => Rep::Word,
        }
    }
}

/// What the load of a global goes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Global {
    pub func: FuncId,
    pub pc: u32,
    /// The function it is taken for.
    pub expect: Option<FuncId>,
}

#[derive(Clone, Debug)]
pub enum JsNode {
    /// Has the runtime find the code by what it writes down of its calls ([`Record`]).
    Link,
    /// Whether the stack has room for the function.
    Enter(Fs),
    /// Where the context of the realm has something that stays the same while machine code runs.
    Realm(V, i32),
    /// A word that machine code was passed as a value: it may be an `i32` with a tag.
    Plain(V),
    /// The value as machine code passes it on.
    Pass(V),
    Box(V),
    /// The word of a context, by its address; of none, `undefined`.
    BoxContext(V),
    /// The address in a word.
    Untag(V),
    UnboxInt(V, Fs),
    UnboxFloat(V, Fs),
    FloatToInt(V, Fs),
    /// The `i32` with the low bits of a float without its fraction, as bitwise operators take it; goes back when it is too large for this, or no number.
    LowInt(V, Fs),
    CheckObject(V, Fs),
    CheckString(V, Fs),
    /// That it is the private name with this number.
    CheckPrivate(V, u64, Fs),
    CheckNotHole(V, Fs),
    CheckNotLazy(V, Fs),
    CheckFunc(V, FuncId, Fs),
    CheckNative(V, u64, Fs),
    /// `Boolean(v)`.
    Truthy(V),
    /// `===`.
    Same(V, V),
    /// `==`; goes back when one is to be converted for it.
    Equal(V, V, Fs),
    /// A property of the value, which is found in one of these ways, or else by this.
    Found(V, Box<Ways>, Helper, Fs),
    /// The same of an object; goes back when it is found in none of them.
    FoundIn(V, Box<Ways>, Fs),
    /// How many elements an array has.
    ArrayLength(V, Fs),
    /// The shape of an object, which is a typed array or else none.
    CheckShape(V, Option<ShapeKey>, bool, Fs),
    /// The address of the getter of the accessor the word is, or of its setter.
    Accessor(V, bool, Fs),
    /// How many elements a typed array has, which are all in its buffer.
    TypedCount(V, Fs),
    /// Where the elements of the typed array `.0` start, of this kind and all in its buffer, to write them or not.
    TypedBytes(V, ElementKind, bool, Fs),
    /// How many elements the typed array `.0` has, of which `.1` is where they start.
    TypedLength(V, V),
    /// Where slot `.1` of the context `.0` is.
    ContextCell(V, u32),
    /// Stores a value in a cell of the heap, of this memory.
    StoreCell(V, i32, V, Memory),
    /// A state only when it can throw.
    Call(Helper, Vec<V>, Option<Fs>),
    /// Calls a function by the address of the address of its code: the callee, `this` and arguments.
    CallJit(FuncId, u64, Vec<V>, Fs),
    /// By the number and the address of its cache; what it is read from.
    Global(Global, (u32, u64), Memory, Fs),
    /// A global was stored in place: what is cached of globals no longer holds.
    GlobalStored,
}

macro_rules! operands {
    ($node:expr, $f:ident) => {
        match $node {
            JsNode::Link | JsNode::Enter(_) | JsNode::Global(..) | JsNode::GlobalStored => {}
            JsNode::Realm(a, _)
            | JsNode::Plain(a)
            | JsNode::Pass(a)
            | JsNode::Box(a)
            | JsNode::BoxContext(a)
            | JsNode::Untag(a)
            | JsNode::UnboxInt(a, _)
            | JsNode::UnboxFloat(a, _)
            | JsNode::FloatToInt(a, _)
            | JsNode::LowInt(a, _)
            | JsNode::CheckObject(a, _)
            | JsNode::CheckString(a, _)
            | JsNode::CheckPrivate(a, ..)
            | JsNode::CheckNotHole(a, _)
            | JsNode::CheckNotLazy(a, _)
            | JsNode::CheckFunc(a, ..)
            | JsNode::CheckNative(a, ..)
            | JsNode::CheckShape(a, ..)
            | JsNode::Accessor(a, ..)
            | JsNode::Truthy(a)
            | JsNode::Found(a, ..)
            | JsNode::FoundIn(a, ..)
            | JsNode::ArrayLength(a, _)
            | JsNode::TypedCount(a, _)
            | JsNode::TypedBytes(a, ..)
            | JsNode::ContextCell(a, _) => $f(a),
            JsNode::StoreCell(a, _, b, _) | JsNode::TypedLength(a, b) | JsNode::Same(a, b) | JsNode::Equal(a, b, _) => {
                $f(a);
                $f(b);
            }
            JsNode::Call(_, args, _) | JsNode::CallJit(_, _, args, _) => args.into_iter().for_each($f),
        }
    };
}

impl Node for JsNode {
    fn saved(&self) -> Option<V> {
        match self {
            Self::Plain(a) | Self::Pass(a) | Self::Box(a) | Self::Untag(a) => Some(*a),
            _ => None,
        }
    }

    fn operands(&self, f: &mut dyn FnMut(V)) {
        let mut each = |v: &V| f(*v);
        operands!(self, each);
    }

    fn operands_mut(&mut self, f: &mut dyn FnMut(&mut V)) {
        operands!(self, f);
    }

    fn frame_state(&self) -> Option<Fs> {
        match self {
            Self::Enter(fs)
            | Self::UnboxInt(_, fs)
            | Self::UnboxFloat(_, fs)
            | Self::FloatToInt(_, fs)
            | Self::LowInt(_, fs)
            | Self::CheckObject(_, fs)
            | Self::CheckString(_, fs)
            | Self::CheckPrivate(.., fs)
            | Self::CheckNotHole(_, fs)
            | Self::CheckNotLazy(_, fs)
            | Self::CheckFunc(.., fs)
            | Self::CheckNative(.., fs)
            | Self::CheckShape(.., fs)
            | Self::Accessor(.., fs)
            | Self::Equal(.., fs)
            | Self::Found(.., fs)
            | Self::FoundIn(.., fs)
            | Self::ArrayLength(_, fs)
            | Self::TypedCount(_, fs)
            | Self::TypedBytes(.., fs)
            | Self::CallJit(.., fs)
            | Self::Global(.., fs) => Some(*fs),
            Self::Call(.., fs) => *fs,
            _ => None,
        }
    }

    fn set_frame_state(&mut self, to: Fs) {
        match self {
            Self::UnboxInt(_, fs)
            | Self::UnboxFloat(_, fs)
            | Self::FloatToInt(_, fs)
            | Self::LowInt(_, fs)
            | Self::CheckObject(_, fs)
            | Self::CheckString(_, fs)
            | Self::CheckPrivate(.., fs)
            | Self::CheckNotHole(_, fs)
            | Self::CheckNotLazy(_, fs)
            | Self::CheckFunc(.., fs)
            | Self::CheckNative(.., fs)
            | Self::CheckShape(.., fs)
            | Self::Accessor(.., fs)
            | Self::Equal(.., fs)
            | Self::Found(.., fs)
            | Self::FoundIn(.., fs)
            | Self::ArrayLength(_, fs)
            | Self::TypedCount(_, fs)
            | Self::TypedBytes(.., fs)
            | Self::Global(.., fs) => *fs = to,
            _ => {}
        }
    }

    fn effect(&self) -> Effect {
        match self {
            Self::Realm(..) | Self::Plain(_) | Self::Pass(_) | Self::Box(_) | Self::BoxContext(_) | Self::Untag(_) | Self::Truthy(_) | Self::Same(..) => Effect::Pure,
            Self::ContextCell(..) | Self::TypedLength(..) => Effect::Read(STRUCTURE),
            Self::UnboxInt(..)
            | Self::UnboxFloat(..)
            | Self::FloatToInt(..)
            | Self::LowInt(..)
            | Self::CheckObject(..)
            | Self::CheckString(..)
            | Self::CheckPrivate(..)
            | Self::CheckNotHole(..)
            | Self::CheckNotLazy(..)
            | Self::Equal(..) => Effect::Guard,
            Self::CheckFunc(..) | Self::CheckNative(..) | Self::CheckShape(..) | Self::Accessor(..) | Self::ArrayLength(..) | Self::TypedCount(..) | Self::TypedBytes(..) => Effect::Look(STRUCTURE),
            Self::FoundIn(..) => Effect::Look(STRUCTURE.and(PROPERTIES)),
            Self::Global(_, _, memory, _) => Effect::Look(*memory),
            Self::Call(h, ..) if h.is_quiet() => Effect::Fixed,
            Self::StoreCell(.., memory) => Effect::Write(*memory),
            Self::GlobalStored => Effect::Write(GLOBALS),
            Self::Link => Effect::Write(Memory::NONE),
            Self::Enter(_) | Self::Call(..) | Self::Found(..) | Self::CallJit(..) => Effect::Write(Memory::ALL),
        }
    }
}

/// The runtime's functions, by address: `helper(ctx, id, a, b, c, d)`, `alloc`, which is it for `Helper::Alloc`, `store(ctx, cell, word)`, through the
/// collector's barrier, and `enter(ctx, frame)`, called when the frame is below `Shared::stack_floor`: not 0 when it is too deep.
#[derive(Clone, Copy)]
pub struct Host {
    pub helper: u64,
    pub alloc: u64,
    pub store: u64,
    pub enter: u64,
}

/// For which calls machine code writes down what its frames hold ([`Record`]), so that the heap can be collected in them.
///
/// Writing costs a call as much as some instructions, which a small function that calls itself would notice. So a function is quiet when neither it nor what it
/// calls has such a call: to call it only the place is written down, and while it runs nothing is collected. It stays quiet whatever its code is later.
#[derive(Default)]
pub struct Keeping {
    /// The code is of a quiet function.
    pub quiet: bool,
    /// The quiet functions it calls.
    pub callees: BTreeSet<FuncId>,
    /// The instructions whose whole work is the call that machine code makes at them: the interpreter can go on behind them with what it gave.
    pub calls: BTreeSet<(FuncId, u32)>,
}

/// A call that machine code makes.
pub struct Place {
    pub state: Fs,
    /// Each value the state reads, in the order of `FrameState::values`; empty when they are not written down ([`Record::KNOWN`]).
    words: Vec<(Kept, Rep)>,
}

#[derive(Clone, Copy)]
enum Kept {
    Bits(u64),
    /// By the word from `Record::VALUES` on.
    At(usize),
}

impl Place {
    /// The bits and types of the values, from the words that were written down.
    pub fn words(&self, word: impl Fn(usize) -> u64) -> impl Iterator<Item = (u64, Rep)> {
        self.words.iter().map(move |&(kept, rep)| {
            let bits = match kept {
                Kept::Bits(bits) => bits,
                Kept::At(i) => word(i),
            };
            (bits, rep)
        })
    }
}

/// A call of the runtime: what for, with how many operands, and whether the frames are written down.
#[derive(Clone, Copy)]
pub struct HelperCall {
    pub helper: Helper,
    pub operands: usize,
    pub waits: bool,
}

/// What the runtime has to know of the code.
#[derive(Default)]
pub struct Expanded {
    /// By their number after the first.
    pub calls: Vec<HelperCall>,
    pub places: Vec<Place>,
    /// Whether it has a [`Record`].
    pub linked: bool,
}

/// Has the engine's operations stand for the nodes of JavaScript.
pub struct Expansion {
    host: Host,
    /// The number of the first helper call, and of the first place.
    first: u64,
    keeping: Keeping,
    made: Expanded,
}

/// What objects, functions and contexts are made of, besides the values in them: shapes, prototypes, where their cells are. Only the runtime writes it.
const STRUCTURE: Memory = Memory::of(0);
/// The variables in contexts, a script's `let` among them.
pub const VARIABLES: Memory = Memory::of(1);
/// The properties of objects, those of the global object among them.
pub const PROPERTIES: Memory = Memory::of(2);
/// What is cached of globals.
pub const GLOBALS: Memory = Memory::of(3);
/// The bytes of buffers.
const BYTES: Memory = Memory::of(4);

/// A word of an object, a function or a context that is no value a program stores, wherever its address is at hand.
pub const FIELD: Access = Access { anywhere: true, memory: STRUCTURE, ..Access::WORD };

/// How an element of a typed array of the kind is read or written.
pub fn element_access(kind: ElementKind) -> Access {
    let bytes = u8::try_from(kind.size()).expect("at most 8");
    Access { bytes, signed: matches!(kind, ElementKind::Int8 | ElementKind::Int16), anywhere: false, memory: BYTES }
}

type Cursor<'c, 'g> = &'c mut jellygas::Cursor<'g, Js>;

/// How the operations are put, in short.
struct Ops;

/// Where machine code goes when it meets what it has no way for.
#[derive(Clone, Copy)]
enum Else {
    /// Back to the interpreter.
    Back(Fs, Reason),
    /// To the other way of an attempt.
    Miss(Miss),
}

impl Else {
    /// Goes there unless `x` is `want`.
    fn unless(self, c: Cursor, x: V, want: bool) {
        match self {
            Self::Back(fs, why) => Ops::check(c, x, want, fs, why),
            Self::Miss(miss) => c.unless(x, want, miss),
        }
    }
}

impl Ops {
    fn bits(c: Cursor, x: u64, rep: Rep) -> V {
        c.push(Op::Bits(x), rep)
    }

    fn convert(c: Cursor, how: Convert, v: V, rep: Rep) -> V {
        c.push(Op::Convert(how, v), rep)
    }

    /// Of 64-bit integers, with a constant.
    fn with(c: Cursor, op: Binary, v: V, k: u64) -> V {
        let k = Self::bits(c, k, Rep::I64);
        c.push(Op::Binary(op, v, k), Rep::I64)
    }

    fn is(c: Cursor, op: Compare, v: V, k: u64) -> V {
        let k = Self::bits(c, k, c.graph().inst(v).rep);
        c.push(Op::Compare(op, v, k), Rep::Bool)
    }

    fn load(c: Cursor, base: V, off: usize) -> V {
        c.push(Op::Load(Access::WORD, base, i32::try_from(off).expect("a field")), Rep::I64)
    }

    fn narrow(c: Cursor, base: V, off: usize, bytes: u8) -> V {
        c.push(Op::Load(Access { bytes, ..Access::WORD }, base, i32::try_from(off).expect("a field")), Rep::I32)
    }

    fn context(c: Cursor) -> V {
        c.push(Op::Param(0), Rep::I64)
    }

    fn shared(c: Cursor, field: i32) -> V {
        let cx = Self::context(c);
        c.push(Op::Load(Access::WORD, cx, field), Rep::I64)
    }

    fn set_shared(c: Cursor, field: i32, x: V) {
        let cx = Self::context(c);
        c.push(Op::Store(Access::WORD, cx, field, x), Rep::None);
    }

    fn call(c: Cursor, f: u64, args: Vec<V>) -> V {
        let f = Self::bits(c, f, Rep::I64);
        c.push(Op::Call(f, args, Memory::ALL), Rep::I64)
    }

    /// The 64 bits of a word or a float.
    fn raw(c: Cursor, v: V) -> V {
        if c.graph().inst(v).rep == Rep::I64 { v } else { Self::convert(c, Convert::Bits, v, Rep::I64) }
    }

    fn untag(c: Cursor, raw: V) -> V {
        Self::with(c, Binary::And, raw, ValueBits::PAYLOAD)
    }

    fn tag(c: Cursor, raw: V) -> V {
        Self::with(c, Binary::ShrU, raw, ValueBits::TAG_SHIFT.into())
    }

    fn has_tag(c: Cursor, raw: V, tag: u64) -> V {
        let have = Self::tag(c, raw);
        Self::is(c, Compare::Eq, have, tag >> ValueBits::TAG_SHIFT)
    }

    fn is_number(c: Cursor, raw: V) -> V {
        Self::is(c, Compare::LtU, raw, ValueBits::BOXED_MIN)
    }

    /// Whether the bits of `mask` are set in the byte at `base + off`, one of them.
    fn has_bit(c: Cursor, base: V, off: usize, bit: u8) -> V {
        let byte = Self::narrow(c, base, off, 1);
        let mask = Self::bits(c, bit.into(), Rep::I32);
        let set = c.push(Op::Binary(Binary::And, byte, mask), Rep::I32);
        Self::is(c, Compare::Ne, set, 0)
    }

    fn check(c: Cursor, x: V, want: bool, fs: Fs, why: Reason) {
        c.check(x, want, fs, why as u32);
    }

    /// The node `v` is, as long as nothing stands for it.
    fn node(c: Cursor, v: V) -> Option<JsNode> {
        if let Op::Language(n) = &c.graph().inst(v).op { Some(n.clone()) } else { None }
    }

    // ---- values ----

    /// The word of a register's value.
    fn boxed(c: Cursor, v: V) -> V {
        let g = c.graph();
        let rep = g.inst(v).rep;
        match (&g.inst(v).op, rep) {
            (_, Rep::Word) => v,
            // It came out of one
            (Op::Language(JsNode::UnboxInt(w, _) | JsNode::UnboxFloat(w, _) | JsNode::CheckObject(w, _)), _) if g.inst(*w).rep == Rep::Word => *w,
            (Op::Language(JsNode::BoxContext(_)), _) => v,
            (Op::Bits(k), Rep::I32) => {
                let bits = f64::from(Self::int(*k)).to_bits();
                Self::bits(c, bits, Rep::Word)
            }
            (_, Rep::I32) => {
                let f = Self::convert(c, Convert::IntToFloat, v, Rep::F64);
                Self::convert(c, Convert::Bits, f, Rep::Word)
            }
            (_, Rep::F64) => {
                let bits = Self::convert(c, Convert::Bits, v, Rep::Word);
                let nan = Self::bits(c, ValueBits::CANONICAL_NAN, Rep::Word);
                let number = c.push(Op::Compare(Compare::Eq, v, v), Rep::Bool);
                c.push(Op::Select(number, bits, nan), Rep::Word)
            }
            (_, Rep::Bool) => {
                let x = Self::convert(c, Convert::Bits, v, Rep::I64);
                let x = Self::with(c, Binary::Add, x, ValueBits::FALSE);
                Self::convert(c, Convert::Bits, x, Rep::Word)
            }
            (_, Rep::I64) => Self::tagged(c, v, OBJECT_TAG),
            (_, Rep::F32 | Rep::None) => unreachable!("no register has it"),
        }
    }

    #[expect(clippy::cast_possible_truncation, reason = "the low half has it")]
    fn int(bits: u64) -> i32 {
        (bits as u32).cast_signed()
    }

    fn tagged(c: Cursor, address: V, tag: u64) -> V {
        let x = Self::with(c, Binary::Or, address, tag);
        Self::convert(c, Convert::Bits, x, Rep::Word)
    }

    /// The word of `v` as machine code passes it: an `i32` stays one.
    fn passed(c: Cursor, v: V) -> V {
        let int = match Self::node(c, v) {
            Some(JsNode::Plain(raw) | JsNode::Untag(raw)) => return raw,
            Some(JsNode::Box(x) | JsNode::Pass(x)) => x,
            _ => v,
        };
        if c.graph().inst(int).rep != Rep::I32 {
            return Self::boxed(c, v);
        }
        let x = Self::convert(c, Convert::Bits, int, Rep::I64);
        Self::tagged(c, x, INT_TAG)
    }

    /// The float with the bits `raw` as an integer of type `rep`, and whether it is that integer; -0 is none, nor is what is no number.
    fn whole(c: Cursor, raw: V, rep: Rep) -> (V, V) {
        let f = Self::convert(c, Convert::Bits, raw, Rep::F64);
        let i = Self::convert(c, Convert::Truncate, f, rep);
        let back = Self::convert(c, Convert::IntToFloat, i, Rep::F64);
        let back = Self::convert(c, Convert::Bits, back, Rep::I64);
        (i, c.push(Op::Compare(Compare::Eq, back, raw), Rep::Bool))
    }

    /// The `i32` with the low bits of the float without its fraction, and whether the float is small enough for that.
    fn low_int(c: Cursor, f: V) -> (V, V) {
        let i = Self::convert(c, Convert::Truncate, f, Rep::I64);
        // What does not fit gives the largest or the smallest one
        let above = Self::with(c, Binary::Add, i, 1 << 62);
        let none = Self::bits(c, 0, Rep::I64);
        let fits = c.push(Op::Compare(Compare::Le, none, above), Rep::Bool);
        (Self::convert(c, Convert::Bits, i, Rep::I32), fits)
    }

    /// The number with the bits `raw` as an `i32`; goes back when it is none.
    fn unbox_int(c: Cursor, raw: V, fs: Fs) -> V {
        let (i, exact) = Self::whole(c, raw, Rep::I32);
        c.either(
            exact,
            Rep::None,
            |_| None,
            |c| {
                let number = Self::is_number(c, raw);
                Self::check(c, number, true, fs, Reason::Number);
                Self::check(c, exact, true, fs, Reason::Int);
                None
            },
        );
        i
    }

    /// The address in `v`, whose word has the tag.
    fn pointer(c: Cursor, v: V, tag: u64, fs: Fs) -> V {
        let raw = Self::received(c, v);
        let right = Self::has_tag(c, raw, tag);
        Self::check(c, right, true, fs, Reason::Shape);
        Self::untag(c, raw)
    }

    /// The bits of the value `v`, for who can tell an `i32` with a tag.
    fn received(c: Cursor, v: V) -> V {
        let v = if let Some(JsNode::Plain(raw)) = Self::node(c, v) { raw } else { v };
        let v = Self::boxed(c, v);
        Self::raw(c, v)
    }

    // ---- objects ----

    /// What the object at `p` has beside it, which has the tag `want`: what it calls, or its elements.
    fn callable(c: Cursor, p: V, want: u8, or: Else) -> V {
        let x = Self::load(c, p, Layout::OBJECT_CALL);
        let x = Self::untag(c, x);
        let some = Self::is(c, Compare::Ne, x, 0);
        or.unless(c, some, true);
        let tag = Self::narrow(c, x, 0, 1);
        let right = Self::is(c, Compare::Eq, tag, want.into());
        or.unless(c, right, true);
        x
    }

    fn has_shape(c: Cursor, p: V, shape: Option<ShapeKey>) -> V {
        let have = Self::load(c, p, Layout::OBJECT_SHAPE);
        Self::is(c, Compare::Eq, have, shape.map_or(0, |s| s.id() as u64))
    }

    /// What a shape leaves open: that the object is a typed array or else none, and that one without a shape has no dictionary.
    fn of_shape(c: Cursor, p: V, shape: Option<ShapeKey>, typed: bool, or: Else) {
        if typed {
            Self::callable(c, p, Layout::FAST_TYPED_TAG, or);
        } else {
            let plain = Self::has_bit(c, p, Layout::OBJECT_CLASS, Layout::OBJECT_PLAIN_BIT);
            or.unless(c, plain, true);
        }
        if shape.is_none() {
            let dict = Self::has_bit(c, p, Layout::OBJECT_FLAGS, Layout::OBJECT_DICT_BIT);
            or.unless(c, dict, false);
        }
    }

    fn check_shape(c: Cursor, p: V, shape: Option<ShapeKey>, typed: bool, or: Else) {
        let right = Self::has_shape(c, p, shape);
        or.unless(c, right, true);
        Self::of_shape(c, p, shape, typed, or);
    }

    fn context_cell(c: Cursor, cx: V, i: u32) -> V {
        let p = if let Some(JsNode::BoxContext(p)) = Self::node(c, cx) {
            p
        } else {
            let raw = Self::raw(c, cx);
            Self::untag(c, raw)
        };
        let k = i as usize * Layout::CELL;
        let boxed = Self::load(c, p, Layout::ENV_BOXED_PTR);
        let boxed = Self::with(c, Binary::Add, boxed, k as u64);
        let within = Self::with(c, Binary::Add, p, (Layout::ENV_INLINE_CELLS + k) as u64);
        let tag = Self::narrow(c, p, Layout::ENV_TAG, 1);
        let inline = Self::is(c, Compare::Eq, tag, Layout::ENV_INLINE_TAG.into());
        c.push(Op::Select(inline, within, boxed), Rep::I64)
    }

    /// Where cell `i` of the leaf or node at `base` is.
    fn cell(c: Cursor, base: V, i: V) -> V {
        let off = Self::with(c, Binary::Shl, i, Layout::CELL.trailing_zeros().into());
        let at = c.push(Op::Binary(Binary::Add, base, off), Rep::I64);
        Self::with(c, Binary::Add, at, Layout::STORE_CELLS as u64)
    }

    /// The address of the object `o`; `miss` when it is none.
    fn object_or(c: Cursor, o: V, miss: Miss) -> V {
        if c.graph().inst(o).rep == Rep::I64 {
            return o;
        }
        let raw = Self::received(c, o);
        let object = Self::has_tag(c, raw, OBJECT_TAG);
        c.unless(object, true, miss);
        Self::untag(c, raw)
    }

    /// The integer `k` in 64 bits, one below 0 past every length; `miss` when it is none.
    fn index_or(c: Cursor, k: V, miss: Miss) -> V {
        if c.graph().inst(k).rep == Rep::I32 {
            return Self::convert(c, Convert::Bits, k, Rep::I64);
        }
        let raw = Self::received(c, k);
        let (i, whole) = Self::whole(c, raw, Rep::I64);
        c.unless(whole, true, miss);
        i
    }

    /// The address of the cell of element `k` of `o`; `miss` when `o` is no array, has no such element or so many that they are in more than two levels.
    fn element(c: Cursor, o: V, k: V, miss: Miss) -> V {
        const FAN: u64 = Layout::STORE_FAN as u64;
        const NODE: u64 = Layout::STORE_NODE as u64;
        let at = Self::object_or(c, o, miss);
        let array = Self::has_bit(c, at, Layout::OBJECT_CLASS, Layout::OBJECT_ARRAY_BIT);
        c.unless(array, true, miss);
        let i = Self::index_or(c, k, miss);
        let len = Self::narrow(c, at, Layout::ARRAY_LEN, 4);
        let len = Self::convert(c, Convert::Bits, len, Rep::I64);
        let there = c.push(Op::Compare(Compare::LtU, i, len), Rep::Bool);
        c.unless(there, true, miss);
        let root = Self::load(c, at, Layout::ARRAY_ROOT);
        let root = Self::untag(c, root);
        let head = Self::load(c, root, 0);
        let leaf = Self::is(c, Compare::LtU, head, NODE);
        let cells = c.choose(
            leaf,
            Rep::I64,
            |_| Some(root),
            |c| {
                let one = Self::is(c, Compare::Eq, head, NODE + 1);
                c.unless(one, true, miss);
                let kid = Self::with(c, Binary::ShrU, i, FAN.trailing_zeros().into());
                let kid = Self::cell(c, root, kid);
                let kid = Self::load(c, kid, 0);
                let none = Self::is(c, Compare::LtU, kid, WORD_POINTER_MIN);
                c.unless(none, false, miss);
                Some(Self::untag(c, kid))
            },
        );
        let i = Self::with(c, Binary::And, i, FAN - 1);
        Self::cell(c, cells.expect("a value"), i)
    }
}

impl Expansion {
    pub fn new(host: Host, first: u64, keeping: Keeping) -> Self {
        Self { host, first, keeping, made: Expanded::default() }
    }

    /// Replaces the nodes of JavaScript in `g`.
    pub fn run(mut self, g: &mut Graph<Js>) -> Expanded {
        let calls = g.blocks().flat_map(|(_, b)| b.insts()).filter(|&&v| matches!(g.inst(v).op, Op::Language(JsNode::Call(.., Some(_)) | JsNode::Found(..) | JsNode::CallJit(..))));
        if let Some(most) = calls.map(|&v| self.keeps(g, v).unwrap_or(0)).max() {
            self.made.linked = true;
            g.reserve(u32::try_from(most).expect("a few") + Record::VALUES.cast_unsigned() / 8);
        }
        g.expand(|n, c| self.node(n, c));
        self.made
    }

    /// How many values are written down for `v`, when it is a call that wants it.
    fn keeps(&self, g: &Graph<Js>, v: V) -> Option<usize> {
        match &g.inst(v).op {
            Op::Language(JsNode::Call(h, _, Some(fs))) if h.may_wait() => self.fits(g, *fs),
            Op::Language(JsNode::CallJit(f, .., fs)) if !self.keeping.callees.contains(f) => self.fits(g, *fs),
            _ => None,
        }
    }

    /// How many values the state `fs` reads, when they can be written down.
    fn fits(&self, g: &Graph<Js>, fs: Fs) -> Option<usize> {
        let state = g.state(fs);
        let at = state.frames.last()?;
        if self.keeping.quiet || !self.keeping.calls.contains(&(at.func.id, at.pc)) {
            return None;
        }
        let mut read = BTreeSet::new();
        state.values(|v| _ = read.insert(v));
        (read.len() <= Record::MOST).then_some(read.len())
    }

    /// Writes down that the call that comes next is at `fs`, and with `values` what is in its frames.
    fn write_down(&mut self, c: Cursor, fs: Fs, values: bool) {
        let mut read = Vec::new();
        if values {
            c.graph().state(fs).values(|v| read.push(v));
        }
        let at = c.push(Op::Reserved(0), Rep::I64);
        let mut slots: Vec<V> = Vec::new();
        let mut words = Vec::with_capacity(read.len());
        for v in read {
            let inst = c.graph().inst(v);
            let rep = inst.rep;
            let kept = if let Op::Bits(bits) = inst.op {
                Kept::Bits(bits)
            } else {
                Kept::At(slots.iter().position(|&x| x == v).unwrap_or_else(|| {
                    let word = match rep {
                        Rep::Bool => {
                            let (yes, no) = (Ops::bits(c, 1, Rep::I64), Ops::bits(c, 0, Rep::I64));
                            c.push(Op::Select(v, yes, no), Rep::I64)
                        }
                        _ => v,
                    };
                    let access = Access { bytes: if matches!(rep, Rep::I32 | Rep::F32) { 4 } else { 8 }, ..Access::WORD };
                    let n = slots.len();
                    c.push(Op::Store(access, at, Record::VALUES + 8 * i32::try_from(n).expect("a few"), word), Rep::None);
                    slots.push(v);
                    n
                }))
            };
            words.push((kept, rep));
        }
        let place = self.first + self.made.places.len() as u64;
        let place = Ops::bits(c, if values { place | Record::KNOWN } else { place }, Rep::I64);
        self.made.places.push(Place { state: fs, words });
        c.push(Op::Store(Access::WORD, at, Record::PLACE, place), Rep::None);
    }

    fn node(&mut self, n: &JsNode, c: Cursor) -> Option<V> {
        match *n {
            JsNode::Link if self.made.linked => {
                let at = c.push(Op::Reserved(0), Rep::I64);
                let outer = Ops::shared(c, Shared::HELD);
                c.push(Op::Store(Access::WORD, at, Record::OUTER, outer), Rep::None);
                Ops::set_shared(c, Shared::HELD, at);
                None
            }
            JsNode::Link => None,
            JsNode::Enter(fs) => {
                let floor = Ops::shared(c, Shared::STACK_FLOOR);
                let frame = c.push(Op::Reserved(0), Rep::I64);
                let fits = c.push(Op::Compare(Compare::LeU, floor, frame), Rep::Bool);
                let enter = self.host.enter;
                c.either(
                    fits,
                    Rep::None,
                    |_| None,
                    |c| {
                        let cx = Ops::context(c);
                        let deep = Ops::call(c, enter, vec![cx, frame]);
                        let fine = Ops::is(c, Compare::Eq, deep, 0);
                        Ops::check(c, fine, true, fs, Reason::Depth);
                        None
                    },
                )
            }
            JsNode::Realm(cx, field) => Some(c.push(Op::Load(Access { memory: Memory::NONE, ..FIELD }, cx, field), Rep::I64)),
            JsNode::Plain(w) => {
                let raw = Ops::raw(c, w);
                let int = Ops::has_tag(c, raw, INT_TAG);
                let i = Ops::convert(c, Convert::Bits, raw, Rep::I32);
                let f = Ops::convert(c, Convert::IntToFloat, i, Rep::F64);
                let f = Ops::convert(c, Convert::Bits, f, Rep::Word);
                Some(c.push(Op::Select(int, f, w), Rep::Word))
            }
            JsNode::Pass(v) => Some(Ops::passed(c, v)),
            JsNode::Box(v) => Some(Ops::boxed(c, v)),
            JsNode::BoxContext(p) => {
                // A script has none, which is undefined for the interpreter; the collector would follow a tagged null
                let w = Ops::tagged(c, p, CONTEXT_TAG);
                let some = Ops::is(c, Compare::Ne, p, 0);
                let none = Ops::bits(c, ValueBits::UNDEFINED, Rep::Word);
                Some(c.push(Op::Select(some, w, none), Rep::Word))
            }
            JsNode::Untag(w) => {
                let raw = Ops::raw(c, w);
                Some(Ops::untag(c, raw))
            }
            JsNode::UnboxInt(v, fs) => {
                let raw = Ops::received(c, v);
                if !matches!(Ops::node(c, v), Some(JsNode::Plain(_))) {
                    return Some(Ops::unbox_int(c, raw, fs));
                }
                let int = Ops::has_tag(c, raw, INT_TAG);
                c.either(int, Rep::I32, |c| Some(Ops::convert(c, Convert::Bits, raw, Rep::I32)), |c| Some(Ops::unbox_int(c, raw, fs)))
            }
            JsNode::UnboxFloat(v, fs) => {
                let raw = Ops::raw(c, v);
                let number = Ops::is_number(c, raw);
                Ops::check(c, number, true, fs, Reason::Number);
                Some(Ops::convert(c, Convert::Bits, raw, Rep::F64))
            }
            JsNode::FloatToInt(f, fs) => {
                let raw = Ops::raw(c, f);
                let (i, exact) = Ops::whole(c, raw, Rep::I32);
                Ops::check(c, exact, true, fs, Reason::Int);
                Some(i)
            }
            JsNode::LowInt(f, fs) => {
                let (i, fits) = Ops::low_int(c, f);
                Ops::check(c, fits, true, fs, Reason::Number);
                Some(i)
            }
            JsNode::CheckObject(v, fs) => Some(Ops::pointer(c, v, OBJECT_TAG, fs)),
            JsNode::CheckString(v, fs) => Some(Ops::pointer(c, v, STRING_TAG, fs)),
            JsNode::CheckPrivate(v, id, fs) => {
                let p = Ops::pointer(c, v, SYMBOL_TAG, fs);
                let found = c.push(Op::Load(Access { memory: Memory::NONE, ..FIELD }, p, i32::try_from(Layout::SYMBOL_PRIVATE).expect("a field")), Rep::I64);
                let right = Ops::is(c, Compare::Eq, found, id);
                Ops::check(c, right, true, fs, Reason::Shape);
                None
            }
            JsNode::CheckNotHole(v, fs) => {
                let hole = Ops::is(c, Compare::Eq, v, ValueBits::UNINIT);
                Ops::check(c, hole, false, fs, Reason::Hole);
                None
            }
            JsNode::CheckNotLazy(v, fs) => {
                let raw = Ops::raw(c, v);
                let tag = Ops::tag(c, raw);
                let lazy = Ops::is(c, Compare::Eq, tag, Value::LAZY_TAG);
                Ops::check(c, lazy, false, fs, Reason::Shape);
                None
            }
            JsNode::CheckFunc(p, f, fs) => {
                let x = Ops::callable(c, p, Layout::FAST_CLOSURE_TAG, Else::Back(fs, Reason::Func));
                let id = Ops::narrow(c, x, Layout::FAST_CLOSURE + Layout::CLOSURE_FUNC, 4);
                let right = Ops::is(c, Compare::Eq, id, f.0.into());
                Ops::check(c, right, true, fs, Reason::Func);
                None
            }
            JsNode::CheckNative(p, native, fs) => {
                let x = Ops::callable(c, p, Layout::FAST_NATIVE_TAG, Else::Back(fs, Reason::Shape));
                let f = Ops::load(c, x, Layout::FAST_NATIVE_FN);
                let right = Ops::is(c, Compare::Eq, f, native);
                Ops::check(c, right, true, fs, Reason::Shape);
                None
            }
            JsNode::TypedBytes(p, kind, write, fs) => Some(Ops::typed_bytes(c, p, kind, write, fs)),
            JsNode::TypedLength(p, _) => Some(Ops::typed_length(c, p)),
            JsNode::TypedCount(p, fs) => Some(Ops::typed_count(c, p, fs)),
            JsNode::Truthy(v) => self.truthy(c, v),
            JsNode::Same(a, b) => self.same(c, a, b),
            JsNode::Equal(a, b, fs) => self.equal(c, a, b, fs),
            JsNode::ArrayLength(p, fs) => {
                let array = Ops::has_bit(c, p, Layout::OBJECT_CLASS, Layout::OBJECT_ARRAY_BIT);
                Ops::check(c, array, true, fs, Reason::Shape);
                let n = Ops::array_length(c, p, Else::Back(fs, Reason::Shape));
                let short = Ops::is(c, Compare::Le, n, u64::from(u32::MAX));
                Ops::check(c, short, false, fs, Reason::Shape);
                Some(n)
            }
            JsNode::CheckShape(p, shape, typed, fs) => {
                Ops::check_shape(c, p, shape, typed, Else::Back(fs, Reason::Shape));
                None
            }
            JsNode::Accessor(v, set, fs) => {
                let raw = Ops::raw(c, v);
                let accessor = Ops::has_tag(c, raw, ACCESSOR_TAG);
                Ops::check(c, accessor, true, fs, Reason::Shape);
                let p = Ops::untag(c, raw);
                let f = Ops::load(c, p, if set { Layout::ACCESSOR_SET } else { Layout::ACCESSOR_GET });
                let some = Ops::is(c, Compare::Ne, f, 0);
                Ops::check(c, some, true, fs, Reason::Shape);
                Some(f)
            }
            JsNode::ContextCell(cx, i) => Some(Ops::context_cell(c, cx, i)),
            JsNode::StoreCell(base, off, v, _) => {
                let cell = if off == 0 { base } else { Ops::with(c, Binary::Add, base, i64::from(off).cast_unsigned()) };
                let w = Ops::boxed(c, v);
                self.store(c, cell, w);
                None
            }
            JsNode::Call(h, ref args, fs) => self.helper(c, h, args, fs),
            JsNode::Found(v, ref ways, h, fs) => c.attempt(Rep::Word, |c, miss| Some(Ops::found(c, v, ways, Else::Miss(miss))), |c| self.helper(c, h, &[v], Some(fs))),
            JsNode::FoundIn(v, ref ways, fs) => Some(Ops::found(c, v, ways, Else::Back(fs, Reason::Shape))),
            JsNode::CallJit(f, at, ref args, fs) => {
                /// The context, the callee, its receiver and the first arguments.
                const REGISTERS: usize = 3 + REGISTER_ARGS;
                let mut words = vec![Ops::context(c)];
                words.extend(args.iter().map(|&x| Ops::passed(c, x)).collect::<Vec<_>>());
                let more = words.split_off(words.len().min(REGISTERS));
                while words.len() < REGISTERS {
                    words.push(Ops::bits(c, ValueBits::UNDEFINED, Rep::I64));
                }
                let at = Ops::bits(c, at, Rep::I64);
                let code = Ops::load(c, at, 0);
                let values = !self.keeping.callees.contains(&f) && self.fits(c.graph(), fs).is_some();
                self.write_down(c, fs, values);
                for (at, w) in (Shared::ARGS..).step_by(8).skip(REGISTERS - 1).zip(more) {
                    Ops::set_shared(c, at, w);
                }
                let w = c.push(Op::Call(code, words, Memory::ALL), Rep::Word);
                // Who is called leaves its own there
                let at = c.push(Op::Reserved(0), Rep::I64);
                Ops::set_shared(c, Shared::HELD, at);
                Self::pending(c, fs);
                Some(w)
            }
            JsNode::Global(_, (k, cache), _, fs) => {
                let cache = Ops::bits(c, cache, Rep::I64);
                let epoch = Ops::shared(c, Shared::EPOCH);
                let seen = Ops::load(c, cache, 0);
                let hit = c.push(Op::Compare(Compare::Eq, epoch, seen), Rep::Bool);
                c.either(
                    hit,
                    Rep::Word,
                    |c| Some(c.push(Op::Load(Access::WORD, cache, 8), Rep::Word)),
                    |c| {
                        let w = self.call(c, Helper::GlobalProbe(k), vec![cache]);
                        Self::right(c, fs, Reason::Func);
                        Self::pending(c, fs);
                        Some(w)
                    },
                )
            }
            // The runtime takes the epoch over whenever it is called, and gives out later ones
            JsNode::GlobalStored => {
                let epoch = Ops::shared(c, Shared::EPOCH);
                let next = Ops::with(c, Binary::Add, epoch, 1);
                Ops::set_shared(c, Shared::EPOCH, next);
                None
            }
        }
    }

    /// Goes back when the runtime has missed.
    fn right(c: Cursor, fs: Fs, reason: Reason) {
        let miss = Ops::shared(c, Shared::MISS);
        let right = Ops::is(c, Compare::Eq, miss, 0);
        Ops::check(c, right, true, fs, reason);
    }

    /// Goes back when what was called has thrown.
    fn pending(c: Cursor, fs: Fs) {
        let threw = Ops::shared(c, Shared::PENDING);
        let fine = Ops::is(c, Compare::Eq, threw, 0);
        Ops::check(c, fine, true, fs, Reason::Throw);
    }

    /// Stores a word in a cell of the heap: in place when neither the old one nor the new is a pointer, else through the collector's barrier.
    fn store(&self, c: Cursor, cell: V, w: V) {
        let raw = Ops::raw(c, w);
        let old = Ops::load(c, cell, 0);
        let any = c.push(Op::Binary(Binary::Or, old, raw), Rep::I64);
        let simple = Ops::is(c, Compare::LtU, any, WORD_POINTER_MIN);
        let store = self.host.store;
        let place = |c: Cursor| {
            c.push(Op::Store(Access::WORD, cell, 0, raw), Rep::None);
            None
        };
        c.either(simple, Rep::None, place, |c| {
            let cx = Ops::context(c);
            Ops::call(c, store, vec![cx, cell, raw]);
            None
        });
    }

    /// Calls the runtime for `h` with these words; what it gives, as the type that has.
    fn call(&mut self, c: Cursor, h: Helper, mut words: Vec<V>) -> V {
        const IN_REGISTERS: usize = 4;
        let id = self.first + self.made.calls.len() as u64;
        self.made.calls.push(HelperCall { helper: h, operands: words.len(), waits: false });
        if words.len() > IN_REGISTERS {
            assert!(words.len() <= ARGS_WORDS, "a helper call with too many operands");
            let n = words.len() as u64;
            for (at, w) in (Shared::ARGS..).step_by(8).zip(words) {
                Ops::set_shared(c, at, w);
            }
            words = vec![Ops::bits(c, n, Rep::I64)];
        }
        let args = [Ops::context(c), Ops::bits(c, id, Rep::I64)].into_iter().chain(words).collect();
        let w = Ops::call(c, if matches!(h, Helper::Alloc(_)) { self.host.alloc } else { self.host.helper }, args);
        match h.rep() {
            Rep::Bool => Ops::is(c, Compare::Ne, w, 0),
            rep @ (Rep::F64 | Rep::Word) => Ops::convert(c, Convert::Bits, w, rep),
            _ => w,
        }
    }

    /// A call that may be waited for, in which the heap can be collected if the frames can be written down.
    fn waited(&mut self, c: Cursor, h: Helper, words: Vec<V>, fs: Fs) -> V {
        let waits = self.fits(c.graph(), fs).is_some();
        self.write_down(c, fs, waits);
        let w = self.call(c, h, words);
        self.made.calls.last_mut().expect("the call").waits = waits;
        Self::pending(c, fs);
        w
    }

    /// A call that may throw.
    fn threw(&mut self, c: Cursor, h: Helper, words: Vec<V>, fs: Fs) -> V {
        self.write_down(c, fs, false);
        let w = self.call(c, h, words);
        Self::pending(c, fs);
        w
    }

    fn helper(&mut self, c: Cursor, h: Helper, args: &[V], fs: Option<Fs>) -> Option<V> {
        match (h, args, fs) {
            (Helper::ModF, &[x, y], _) => Some(self.remainder(c, x, y)),
            (Helper::GetKeyed(.., Element::Unknown | Element::Seen) | Helper::Step, &[o, k], Some(fs)) => c.attempt(
                Rep::Word,
                |c, miss| {
                    let cell = Ops::element(c, o, k, miss);
                    Some(c.push(Op::Load(Access::WORD, cell, 0), Rep::Word))
                },
                |c| {
                    let words = args.iter().map(|&x| Ops::boxed(c, x)).collect();
                    Some(self.threw(c, h, words, fs))
                },
            ),
            (Helper::GetKeyed(.., Element::Typed(kind)), &[o, k], Some(fs)) => c.attempt(
                Rep::Word,
                |c, miss| Some(Ops::typed_get(c, o, k, kind, miss)),
                |c| {
                    let words = args.iter().map(|&x| Ops::boxed(c, x)).collect();
                    Some(self.threw(c, h, words, fs))
                },
            ),
            (Helper::SetKeyed(.., Element::Typed(kind)), &[o, k, x], Some(fs)) => c.attempt(
                Rep::None,
                |c, miss| {
                    Ops::typed_set(c, [o, k, x], kind, miss);
                    None
                },
                |c| {
                    let words = args.iter().map(|&x| Ops::boxed(c, x)).collect();
                    self.threw(c, h, words, fs);
                    None
                },
            ),
            (Helper::SetKeyed(.., Element::Unknown | Element::Seen), &[o, k, x], Some(fs)) => {
                let host = Self::new(self.host, 0, Keeping::default());
                c.attempt(
                    Rep::None,
                    |c, miss| {
                        let cell = Ops::element(c, o, k, miss);
                        let w = Ops::boxed(c, x);
                        host.store(c, cell, w);
                        None
                    },
                    |c| {
                        let words = args.iter().map(|&x| Ops::boxed(c, x)).collect();
                        self.threw(c, h, words, fs);
                        None
                    },
                )
            }
            _ => {
                // The prototype of an object to be made is an address already
                let bare = |i: usize| i == 0 && matches!(h, Helper::Alloc(_));
                let words: Vec<V> = args.iter().enumerate().map(|(i, &x)| if bare(i) { x } else { Ops::boxed(c, x) }).collect();
                if let (Helper::Direct(index, out), Some(fs)) = (h, fs) {
                    let w = self.call(c, Helper::Fast(index, out), words.clone());
                    let miss = Ops::shared(c, Shared::MISS);
                    let done = Ops::is(c, Compare::Eq, miss, 0);
                    return c.either(done, h.rep(), |_| Some(w), |c| Some(self.waited(c, h, words, fs)));
                }
                let w = match fs.filter(|_| h.may_wait()) {
                    Some(fs) => return Some(self.waited(c, h, words, fs)),
                    None => {
                        if let Some(fs) = fs {
                            self.write_down(c, fs, false);
                        }
                        self.call(c, h, words)
                    }
                };
                if let Some(fs) = fs {
                    if matches!(h, Helper::PeekNamed(..)) {
                        Self::right(c, fs, Reason::Shape);
                    }
                    Self::pending(c, fs);
                }
                (h.rep() != Rep::None).then_some(w)
            }
        }
    }

    /// `x % y` of floats: an integer remainder when `x` is an integer from +0 and `y` one from 1, both below 2^63, else the
    /// runtime's. A remainder below zero may be -0, which no integer is.
    fn remainder(&mut self, c: Cursor, x: V, y: V) -> V {
        const END: u64 = i64::MAX as u64;
        let (a, b) = (Ops::raw(c, x), Ops::raw(c, y));
        let r = c.attempt(
            Rep::F64,
            |c, miss| {
                // Out of range the conversion gives an end of the integers, or (x86-64) the least one: neither is let through
                let (a, exact) = Ops::whole(c, a, Rep::I64);
                c.unless(exact, true, miss);
                let small = Ops::is(c, Compare::LtU, a, END);
                c.unless(small, true, miss);
                let by = match c.graph().inst(y).op {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an integer in range")]
                    Op::Bits(k) if (1.0..9_007_199_254_740_992.0).contains(&f64::from_bits(k)) && f64::from_bits(k).fract() == 0.0 => Ops::bits(c, f64::from_bits(k) as u64, Rep::I64),
                    _ => {
                        let (b, exact) = Ops::whole(c, b, Rep::I64);
                        c.unless(exact, true, miss);
                        let less = Ops::with(c, Binary::Add, b, u64::MAX);
                        let small = Ops::is(c, Compare::LtU, less, END - 1);
                        c.unless(small, true, miss);
                        b
                    }
                };
                let r = c.push(Op::Binary(Binary::Rem, a, by), Rep::I64);
                Some(Ops::convert(c, Convert::IntToFloat, r, Rep::F64))
            },
            |c| Some(self.call(c, Helper::ModF, vec![a, b])),
        );
        r.expect("a value")
    }
}

#[cfg(test)]
#[path = "../tests/unit/js_nodes.rs"]
mod tests;
