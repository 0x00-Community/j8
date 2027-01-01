//! JavaScript bytecode as `jellygas` takes it: what each instruction becomes, by what the interpreter has seen of it.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, LiteralValue, Op as Bc};
use j8executor::{CallSeen, Elements, Executor, GlobalFeedback, JitFunction, PropertyFeedback, StringFeedback, TypeHistory};
use j8framework::{BinaryOp, CompareOp, FastInline, FastOut, FuncId, Layout, Lazy, ShapeKey, StorePath, UnaryOp, ValueBits};
use jellygas::{Access, Binary, Compare, Convert, Fs, Here, Inlining, Memory, Op, Overflowing, Rep, Source, Step, V};

mod accessor;
mod typed;
mod ways;

use crate::js_flow::About;
use crate::js_nodes::{Element, FIELD, Func, GLOBALS, Global, Helper, Js, JsNode, Made, PROPERTIES, Store, VARIABLES};
use crate::shared::{ARGS_WORDS, Kind, OBJECT_TAG, Reason, STRING_TAG, Shared};

/// What leaving machine code has taught, by function and instruction.
pub type Hints = BTreeMap<(u32, u32), u8>;

/// Numbers there are not all `i32`.
pub const HINT_FLOAT: u8 = 1;
/// What it works on is not always of the kind the interpreter has seen: the runtime does it.
pub const HINT_GENERIC: u8 = 2;
/// The call is not to be gone into.
pub const HINT_NO_INLINE: u8 = 4;

/// It runs, though the interpreter had not seen it.
pub const HINT_SEEN: u8 = 8;
/// The load met an object of another shape than it was made for.
pub const HINT_SHAPES: u8 = 16;

/// The most parameters of a function that native code is given. Arguments behind the first few lie in the context, where those of a call by the
/// runtime do ([`Shared::ARGS`]), and always as many as it has parameters.
pub const NATIVE_ARGS: usize = ARGS_WORDS - 2;

/// How many arguments are in registers.
pub const REGISTER_ARGS: usize = 3;

/// A native function that can be called without a frame.
#[derive(Clone, Copy)]
pub struct Direct {
    native: u64,
    index: u32,
    arity: u8,
    out: FastOut,
    inline: Option<FastInline>,
}

/// What is read of the realm a function runs in.
#[derive(Clone, Copy)]
pub struct Realm<'e> {
    /// Where slot `i` of the global object, or of the script scope, lies in its store.
    pub paths: &'e dyn Fn(bool, usize) -> Option<StorePath>,
    pub directs: &'e [Direct],
    /// The shape of the global object.
    pub global: Option<ShapeKey>,
    /// The shape of the script scope.
    pub scope: Option<ShapeKey>,
    /// The `next` of the iterators of arrays and of strings.
    pub nexts: [Option<u64>; 2],
    /// The shape of what they give: `value` and `done`.
    pub result: Option<ShapeKey>,
}

impl Realm<'_> {
    pub fn nexts(a: &j8framework::Scope<'_, '_>) -> [Option<u64>; 2] {
        let [array, string, _] = *a.context.builtin_nexts.get();
        [array, string].map(|o| Some(o?.native()?.f as usize as u64))
    }

    pub fn directs(a: &j8framework::Scope<'_, '_>) -> Vec<Direct> {
        a.context.fast_builtins.get().iter().map(|(index, e)| Direct { native: e.native as usize as u64, index, arity: e.call.arity(), out: e.out, inline: e.inline }).collect()
    }
}

/// What a graph goes by, as long as it is built.
pub struct Unit<'e, 'p> {
    exe: &'e Executor<'p>,
    hints: &'e Hints,
    root: FuncId,
    kind: Kind,
    realm: Realm<'e>,
    log: bool,
    seen: RefCell<Seen>,
    /// The parameter that is the context of the runtime.
    context: Cell<V>,
}

#[derive(Default)]
pub struct Seen {
    functions: BTreeMap<u32, Rc<About>>,
    /// The shapes and the functions the code refers to.
    pub shapes: Vec<ShapeKey>,
    pub codes: Vec<FuncId>,
    /// The instructions the interpreter has not run. It is left to them, which finds out what they work on.
    pub unrun: BTreeSet<(FuncId, u32)>,
    /// The cells of the bindings of scripts, by their slots in the script scope. They are looked up in the first block: a binding stays where it is.
    bindings: BTreeMap<usize, V>,
}

impl<'e, 'p> Unit<'e, 'p> {
    pub fn new(exe: &'e Executor<'p>, hints: &'e Hints, root: FuncId, kind: Kind, realm: Realm<'e>, log: bool) -> Self {
        Self { exe, hints, root, kind, realm, log, seen: RefCell::default(), context: Cell::new(0) }
    }

    /// The function the graph is of, and the instruction it is entered at; `None` when it cannot be compiled.
    pub fn source(&'e self) -> Option<(JsSource<'e, 'p>, u32)> {
        let f = self.exe.jit_function(self.root);
        let (argc, construct) = match self.kind {
            Kind::Native(n) => (Some(n.try_into().ok()?), false),
            _ => (None, f.constructs() || f.class_constructor()),
        };
        let mut s = JsSource { u: self, f, about: self.about(f), argc, construct, rest: 0, within: None, ran: f.has_run(), entered: Cell::new(false) };
        let start = match self.kind {
            Kind::Osr(at) => {
                let &(head, _) = s.about.loops.iter().find(|x| x.1 as usize == at)?;
                let end = s.about.around(head).map(|x| x.1).max()?;
                s.within = Some((s.about.around(head).map(|x| x.0).min()?, end));
                head
            }
            _ => 0,
        };
        s.about.ok.then_some((s, start))
    }

    /// What was found on the way.
    pub fn into_seen(self) -> Seen {
        self.seen.into_inner()
    }

    fn about(&self, f: JitFunction<'_>) -> Rc<About> {
        self.seen.borrow_mut().functions.entry(f.id().0).or_insert_with(|| Rc::new(f.into())).clone()
    }

    fn keep(&self, s: Option<ShapeKey>) {
        self.seen.borrow_mut().shapes.extend(s);
    }

    /// Whether what this compiles has the slots of a script's bindings at hand, which what it goes into reaches as globals.
    fn binds_script(&self) -> bool {
        self.exe.jit_binds_script(self.root)
    }
}

/// Something known of values, or of the heap, at a place in the code.
#[derive(Clone, PartialEq)]
pub enum Fact {
    /// The object, which is a typed array or else none, has the shape with this address.
    Shape(V, usize, bool),
    /// What a property has, by the address and offset of its cell.
    Property(V, i32, V),
    /// The address of an object's prototype.
    Proto(V, V),
    /// The word is of the object at this address.
    Object(V, V),
    Func(V, FuncId),
    /// The word is the private name with this number.
    Private(V, u64),
    /// The address is none.
    Null(V),
    Distinct(V, V),
    /// The `i32` is not below 0.
    NotNegative(V),
    /// The context a function was made in.
    Env(V, V),
    /// The context around another.
    Up(V, V),
    /// By function and name.
    Global(u32, usize, V),
}

impl jellygas::Fact for Fact {
    fn lasts(&self) -> bool {
        matches!(self, Self::Object(..) | Self::Func(..) | Self::Private(..) | Self::Null(_) | Self::Distinct(..) | Self::NotNegative(_) | Self::Env(..) | Self::Up(..))
    }

    fn map(&self, f: &dyn Fn(V) -> V) -> Option<Self> {
        Some(match *self {
            Self::Shape(v, s, typed) => Self::Shape(f(v), s, typed),
            Self::Property(b, o, v) => Self::Property(f(b), o, f(v)),
            Self::Proto(p, v) => Self::Proto(f(p), f(v)),
            Self::Object(w, p) => Self::Object(f(w), f(p)),
            Self::Func(v, id) => Self::Func(f(v), id),
            Self::Private(v, id) => Self::Private(f(v), id),
            Self::Null(v) => Self::Null(f(v)),
            Self::Distinct(a, b) => Self::Distinct(f(a), f(b)),
            Self::NotNegative(v) => Self::NotNegative(f(v)),
            Self::Env(w, c) => Self::Env(f(w), f(c)),
            Self::Up(c, up) => Self::Up(f(c), f(up)),
            Self::Global(func, k, v) => Self::Global(func, k, f(v)),
        })
    }
}

/// A function on its way into a graph.
pub struct JsSource<'e, 'p> {
    u: &'e Unit<'e, 'p>,
    f: JitFunction<'e>,
    about: Rc<About>,
    /// How many arguments it is called with, when that is known.
    argc: Option<u32>,
    construct: bool,
    /// How many arguments behind the parameters it is given, when it makes an array of them.
    rest: usize,
    /// The first and the last instruction that is compiled, when not all are. What comes after the loops that are entered is left to the interpreter: it
    /// runs once, and a function it calls that is not compiled would run in an execution inside this code, which can neither pause nor collect.
    within: Option<(u32, u32)>,
    /// The interpreter has run some of it, so that what it has not run is likely not to run.
    ran: bool,
    /// It has just been entered.
    entered: Cell<bool>,
}

/// Why an instruction is not translated.
enum Stop {
    /// The interpreter goes on.
    Unsupported,
    Broken(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Self {
        Self::Broken(e)
    }
}

type R<T> = Result<T, Stop>;
type At<'h, 'e, 'p> = Here<'h, JsSource<'e, 'p>>;
type Flow<'e, 'p> = jellygas::Flow<JsSource<'e, 'p>>;

/// Numbers of one type to work on.
enum Numbers {
    Ints(V, V),
    Floats(V, V),
}

/// How values are put, whatever function it is.
impl<'e, 'p> JsSource<'e, 'p> {
    fn rep(h: &At<'_, 'e, 'p>, v: V) -> Rep {
        h.graph().inst(v).rep
    }

    fn node(h: &At<'_, 'e, 'p>, v: V) -> Option<JsNode> {
        if let Op::Language(n) = &h.graph().inst(v).op { Some(n.clone()) } else { None }
    }

    fn js(h: &mut At<'_, 'e, 'p>, n: JsNode, rep: Rep) -> V {
        h.push(Op::Language(n), rep)
    }

    fn word(h: &mut At<'_, 'e, 'p>, w: u64) -> V {
        h.push(Op::Bits(w), Rep::Word)
    }

    fn int(h: &mut At<'_, 'e, 'p>, i: i32) -> V {
        h.push(Op::Bits(i.cast_unsigned().into()), Rep::I32)
    }

    fn undefined(h: &mut At<'_, 'e, 'p>) -> V {
        Self::word(h, ValueBits::UNDEFINED)
    }

    fn flag(h: &mut At<'_, 'e, 'p>, x: bool) -> V {
        h.push(Op::Bits(x.into()), Rep::Bool)
    }

    fn number(h: &mut At<'_, 'e, 'p>, x: f64) -> V {
        match Self::whole(x) {
            Some(i) => Self::int(h, i),
            None => h.push(Op::Bits(x.to_bits()), Rep::F64),
        }
    }

    /// The `i32` that `x` is; -0 is none.
    #[expect(clippy::cast_possible_truncation, reason = "checked by converting back")]
    fn whole(x: f64) -> Option<i32> {
        let i = x as i32;
        (f64::from(i) == x && !(i == 0 && x.is_sign_negative())).then_some(i)
    }

    fn is_virtual(h: &At<'_, 'e, 'p>, v: V) -> bool {
        h.object(v).is_some()
    }

    fn const_word(h: &At<'_, 'e, 'p>, v: V) -> Option<u64> {
        let i = h.graph().inst(v);
        match i.op {
            Op::Bits(w) if i.rep == Rep::Word && !Self::is_virtual(h, v) => Some(w),
            _ => None,
        }
    }

    fn const_int(h: &At<'_, 'e, 'p>, v: V) -> Option<i32> {
        let i = h.graph().inst(v);
        match i.op {
            #[expect(clippy::cast_possible_truncation, reason = "the low half has it")]
            Op::Bits(x) if i.rep == Rep::I32 => Some((x as u32).cast_signed()),
            _ => None,
        }
    }

    fn binary(h: &mut At<'_, 'e, 'p>, op: Binary, a: V, b: V) -> V {
        let rep = Self::rep(h, a);
        h.push(Op::Binary(op, a, b), rep)
    }

    fn is(h: &mut At<'_, 'e, 'p>, op: Compare, a: V, b: V) -> V {
        h.push(Op::Compare(op, a, b), Rep::Bool)
    }

    fn not(h: &mut At<'_, 'e, 'p>, flag: V) -> V {
        let no = Self::flag(h, false);
        Self::is(h, Compare::Eq, flag, no)
    }

    fn float(h: &mut At<'_, 'e, 'p>, i: V) -> V {
        h.push(Op::Convert(Convert::IntToFloat, i), Rep::F64)
    }

    /// The value as a word, which it is already or came out of.
    fn boxed(h: &mut At<'_, 'e, 'p>, v: V) -> V {
        if Self::rep(h, v) == Rep::Word {
            return v;
        }
        let from = match Self::node(h, v) {
            Some(JsNode::UnboxInt(w, _) | JsNode::UnboxFloat(w, _) | JsNode::CheckObject(w, _)) => Some(w),
            _ => h.facts().iter().find_map(|f| if let Fact::Object(w, p) = f { (*p == v).then_some(*w) } else { None }),
        };
        from.filter(|&w| Self::rep(h, w) == Rep::Word).unwrap_or_else(|| Self::js(h, JsNode::Box(v), Rep::Word))
    }

    fn check(h: &mut At<'_, 'e, 'p>, c: V, want: bool, fs: Fs, why: Reason) {
        let v = h.push(Op::Check(c, want, fs), Rep::None);
        h.note(v, why as u32);
    }

    /// Whether the address is none.
    fn is_null(h: &mut At<'_, 'e, 'p>, p: V) -> V {
        let none = h.push(Op::Bits(0), Rep::I64);
        Self::is(h, Compare::Eq, p, none)
    }

    fn off(x: usize) -> i32 {
        i32::try_from(x).expect("a field")
    }

    /// The address in the word at `base + off`.
    fn address(h: &mut At<'_, 'e, 'p>, access: Access, base: V, off: usize) -> V {
        let w = h.push(Op::Load(access, base, Self::off(off)), Rep::I64);
        let mask = h.push(Op::Bits(ValueBits::PAYLOAD), Rep::I64);
        Self::binary(h, Binary::And, w, mask)
    }

    fn realm(&self, h: &mut At<'_, 'e, 'p>, field: i32) -> V {
        Self::js(h, JsNode::Realm(self.u.context.get(), field), Rep::I64)
    }

    fn string(h: &mut At<'_, 'e, 'p>, address: V) -> V {
        let tag = h.push(Op::Bits(STRING_TAG), Rep::I64);
        let w = Self::binary(h, Binary::Or, address, tag);
        h.push(Op::Convert(Convert::Bits, w), Rep::Word)
    }

    /// Nothing that is known of the heap holds any more.
    fn forget(h: &mut At<'_, 'e, 'p>) {
        h.forget(jellygas::Fact::lasts);
        h.forget_places(|_, _| false);
    }

    fn forget_globals(h: &mut At<'_, 'e, 'p>) {
        h.forget(|f| !matches!(f, Fact::Global(..)));
    }

    /// Has the runtime do what no script runs in.
    fn quiet(h: &mut At<'_, 'e, 'p>, what: Helper, args: Vec<V>) -> V {
        Self::js(h, JsNode::Call(what, args, None), what.rep())
    }

    /// Has the runtime do what may throw or run a script.
    fn helper(h: &mut At<'_, 'e, 'p>, what: Helper, args: &[V]) -> R<V> {
        Self::runs(h, args, what.rep(), |args, fs| JsNode::Call(what, args, Some(fs)))
    }

    /// Pushes a node, of these values, that may throw or run a script.
    fn runs(h: &mut At<'_, 'e, 'p>, args: &[V], rep: Rep, node: impl FnOnce(Vec<V>, Fs) -> JsNode) -> R<V> {
        args.iter().try_for_each(|&a| h.real(a).map(|_| ()))?;
        let args = args.iter().map(|&a| h.latest(a)).collect();
        h.flush()?;
        let fs = h.state();
        let v = Self::js(h, node(args, fs), rep);
        Self::forget(h);
        Ok(v)
    }

    /// Whether it is a word that is `===` to no other word.
    fn plain(h: &At<'_, 'e, 'p>, v: V) -> bool {
        match Self::const_word(h, v) {
            Some(w) => w >= ValueBits::BOXED_MIN && w & !ValueBits::PAYLOAD != STRING_TAG,
            None => matches!(Self::rep(h, v), Rep::I64 | Rep::Bool),
        }
    }

    /// `v === w` for the word of no number or string.
    fn is_word(h: &mut At<'_, 'e, 'p>, v: V, w: u64) -> V {
        if Self::is_virtual(h, v) {
            return Self::flag(h, false);
        }
        let (v, w) = (Self::boxed(h, v), Self::word(h, w));
        Self::is(h, Compare::Eq, v, w)
    }

    fn is_object(h: &mut At<'_, 'e, 'p>, v: V) -> V {
        if Self::is_virtual(h, v) || Self::rep(h, v) != Rep::Word {
            return Self::flag(h, Self::is_virtual(h, v) || Self::rep(h, v) == Rep::I64);
        }
        let word = h.push(Op::Convert(Convert::Bits, v), Rep::I64);
        let mask = h.push(Op::Bits(!ValueBits::PAYLOAD), Rep::I64);
        let (tag, object) = (Self::binary(h, Binary::And, word, mask), h.push(Op::Bits(OBJECT_TAG), Rep::I64));
        Self::is(h, Compare::Eq, tag, object)
    }

    fn nullish(h: &mut At<'_, 'e, 'p>, v: V) -> V {
        let undefined = Self::is_word(h, v, ValueBits::UNDEFINED);
        let null = Self::is_word(h, v, ValueBits::NULL);
        let yes = Self::flag(h, true);
        h.push(Op::Select(undefined, yes, null), Rep::Bool)
    }

    fn truthy(h: &mut At<'_, 'e, 'p>, v: V) -> V {
        if Self::is_virtual(h, v) {
            return Self::flag(h, true);
        }
        match (Self::rep(h, v), Self::const_word(h, v)) {
            (Rep::Bool, _) => v,
            (Rep::I32, _) => {
                let zero = Self::int(h, 0);
                Self::is(h, Compare::Ne, v, zero)
            }
            (Rep::F64, _) => {
                // Neither 0 nor a NaN
                let zero = h.push(Op::Bits(0), Rep::F64);
                let (above, below) = (Self::is(h, Compare::Lt, zero, v), Self::is(h, Compare::Lt, v, zero));
                let yes = Self::flag(h, true);
                h.push(Op::Select(above, yes, below), Rep::Bool)
            }
            (Rep::I64, _) | (_, Some(ValueBits::TRUE)) => Self::flag(h, true),
            (_, Some(ValueBits::FALSE | ValueBits::UNDEFINED | ValueBits::NULL)) => Self::flag(h, false),
            _ => Self::js(h, JsNode::Truthy(v), Rep::Bool),
        }
    }

    /// The constant `v` was before the loops it went through, which may have changed it.
    fn entered_as(h: &At<'_, 'e, 'p>, mut v: V) -> Option<u64> {
        while let Op::Phi(inputs) = &h.graph().inst(v).op {
            // What a loop starts with is older than its phi
            v = *inputs.first().filter(|x| **x < v)?;
        }
        Self::const_word(h, v)
    }

    /// The JavaScript operation of an arithmetic instruction.
    fn binary_op(op: Bc) -> Option<BinaryOp> {
        Some(match op {
            Bc::Add | Bc::AddImm | Bc::LoopInc => BinaryOp::Add,
            Bc::Sub => BinaryOp::Sub,
            Bc::Mul => BinaryOp::Mul,
            Bc::Div => BinaryOp::Div,
            Bc::Mod => BinaryOp::Rem,
            Bc::Exp => BinaryOp::Exp,
            Bc::And | Bc::AndImm => BinaryOp::BitAnd,
            Bc::Or | Bc::OrImm => BinaryOp::BitOr,
            Bc::Xor | Bc::XorImm => BinaryOp::BitXor,
            Bc::Shl | Bc::ShlImm => BinaryOp::Shl,
            Bc::Sar | Bc::SarImm => BinaryOp::Shr,
            Bc::Shr | Bc::ShrImm => BinaryOp::UShr,
            _ => return None,
        })
    }

    /// A comparison: what it compares, and whether its result is negated.
    fn compare_op(op: Bc) -> Option<(CompareOp, bool)> {
        Some(match op {
            Bc::Seq | Bc::JumpIfEq | Bc::JumpIfEqImm => (CompareOp::StrictEq, false),
            Bc::Sne | Bc::JumpIfNe | Bc::JumpIfNeImm => (CompareOp::StrictEq, true),
            Bc::LooseEq => (CompareOp::Eq, false),
            Bc::Slt | Bc::JumpIfLt | Bc::JumpIfLtImm => (CompareOp::Lt, false),
            Bc::JumpIfNotLt | Bc::JumpIfNotLtImm => (CompareOp::Lt, true),
            Bc::Sle | Bc::JumpIfLe | Bc::JumpIfLeImm => (CompareOp::Le, false),
            Bc::JumpIfNotLe | Bc::JumpIfNotLeImm => (CompareOp::Le, true),
            Bc::Sgt | Bc::JumpIfGt | Bc::JumpIfGtImm => (CompareOp::Gt, false),
            Bc::JumpIfNotGt | Bc::JumpIfNotGtImm => (CompareOp::Gt, true),
            Bc::Sge | Bc::JumpIfGe | Bc::JumpIfGeImm => (CompareOp::Ge, false),
            Bc::JumpIfNotGe | Bc::JumpIfNotGeImm => (CompareOp::Ge, true),
            _ => return None,
        })
    }
}

impl<'e, 'p> JsSource<'e, 'p> {
    /// The registers of the arguments behind the parameters, behind all others.
    fn given_rest(&self) -> core::ops::Range<usize> {
        let end = self.nowhere();
        end - self.rest..end
    }

    /// The register behind all others, for what nobody reads.
    fn nowhere(&self) -> usize {
        self.registers() - 1
    }

    /// The registers of `new.target` and the constructed `this`, behind the function's own.
    fn constructed(&self) -> Option<(usize, usize)> {
        let n = self.f.registers();
        self.construct.then_some((n, n + 1))
    }

    /// What leaving machine code taught about the instruction, and what its type history says: strings, `BigInt`s and other values make it generic,
    /// numbers that are no `i32` and overflows make it float.
    fn hint(&self, pc: u32) -> u8 {
        let learned = self.u.hints.get(&(self.f.id().0, pc)).copied().unwrap_or(0);
        let seen = self.f.types(pc as usize);
        let generic = if seen & (TypeHistory::STRING | TypeHistory::BIGINT | TypeHistory::OTHER) != 0 { HINT_GENERIC } else { 0 };
        let float = if seen & (TypeHistory::F64 | TypeHistory::OVERFLOW) != 0 { HINT_FLOAT } else { 0 };
        learned | generic | float
    }

    /// Whether it has worked on numbers, and nothing else.
    fn is_numeric(&self, h: &At<'_, 'e, 'p>) -> bool {
        self.f.types(h.pc() as usize) != 0 && !self.is_generic(h)
    }

    /// Whether leaving machine code there taught that it works on what it was not made for.
    fn has_failed(&self, h: &At<'_, 'e, 'p>) -> bool {
        self.u.hints.get(&(self.f.id().0, h.pc())).is_some_and(|hint| hint & HINT_GENERIC != 0)
    }

    fn is_generic(&self, h: &At<'_, 'e, 'p>) -> bool {
        let hint = self.hint(h.pc());
        hint & HINT_GENERIC != 0 || hint & HINT_SHAPES != 0 && !self.has_ways(h.pc())
    }

    /// Whether the keyed access is of an element of an array.
    fn element(&self, pc: u32) -> Element {
        match self.f.elements(pc as usize) {
            // One that no loop repeats is not worth the code for arrays
            0 if self.about.around(pc).next().is_some() => Element::Unknown,
            seen if seen & Elements::PRESENT != 0 => Element::Seen,
            _ => self.typed_seen(pc).map_or(Element::Never, Element::Typed),
        }
    }

    // ---- numbers ----

    fn as_int(&self, h: &mut At<'_, 'e, 'p>, v: V) -> Option<V> {
        if self.hint(h.pc()) & HINT_FLOAT != 0 || Self::is_virtual(h, v) {
            return None;
        }
        let unbox = match Self::rep(h, v) {
            Rep::I32 => return Some(v),
            Rep::F64 => JsNode::FloatToInt,
            Rep::Word => {
                if let Some(w) = Self::const_word(h, v) {
                    return Self::whole(f64::from_bits(w)).filter(|_| w < ValueBits::BOXED_MIN).map(|i| Self::int(h, i));
                }
                JsNode::UnboxInt
            }
            _ => return None,
        };
        let fs = h.state();
        let i = Self::js(h, unbox(v, fs), Rep::I32);
        h.refine(v, i);
        Some(i)
    }

    /// As bitwise operators take it.
    fn as_low_int(&self, h: &mut At<'_, 'e, 'p>, v: V) -> Option<V> {
        if Self::rep(h, v) == Rep::I32 {
            return Some(v);
        }
        if Self::rep(h, v) != Rep::F64 && self.hint(h.pc()) & HINT_FLOAT == 0 {
            return self.as_int(h, v);
        }
        let f = self.as_float(h, v)?;
        let fs = h.state();
        Some(Self::js(h, JsNode::LowInt(f, fs), Rep::I32))
    }

    fn as_float(&self, h: &mut At<'_, 'e, 'p>, v: V) -> Option<V> {
        if self.is_generic(h) || Self::is_virtual(h, v) {
            return None;
        }
        match Self::rep(h, v) {
            Rep::F64 => Some(v),
            Rep::I32 => Some(Self::float(h, v)),
            Rep::Word => {
                if let Some(w) = Self::const_word(h, v) {
                    return (w < ValueBits::BOXED_MIN).then(|| h.push(Op::Bits(w), Rep::F64));
                }
                let fs = h.state();
                let f = Self::js(h, JsNode::UnboxFloat(v, fs), Rep::F64);
                h.refine(v, f);
                Some(f)
            }
            _ => None,
        }
    }

    fn numbers(&self, h: &mut At<'_, 'e, 'p>, l: V, r: V) -> Option<Numbers> {
        let floats = self.hint(h.pc()) & HINT_FLOAT != 0 || [l, r].iter().any(|&v| Self::rep(h, v) == Rep::F64);
        let mut l = l;
        if !floats && let Some(a) = self.as_int(h, l) {
            // The other may have been the same value
            let r = if l == r { a } else { r };
            if let Some(b) = self.as_int(h, r) {
                return Some(Numbers::Ints(a, b));
            }
            l = a;
        }
        let a = self.as_float(h, l)?;
        let r = if l == r { a } else { r };
        Some(Numbers::Floats(a, self.as_float(h, r)?))
    }

    fn arith(&self, h: &mut At<'_, 'e, 'p>, op: BinaryOp, l: V, r: V) -> R<V> {
        if self.is_generic(h) {
            return Self::helper(h, Helper::Binary(op), &[l, r]);
        }
        let bitwise = match op {
            BinaryOp::BitAnd => Some(Binary::And),
            BinaryOp::BitOr => Some(Binary::Or),
            BinaryOp::BitXor => Some(Binary::Xor),
            BinaryOp::Shl => Some(Binary::Shl),
            BinaryOp::Shr => Some(Binary::Shr),
            BinaryOp::UShr => Some(Binary::ShrU),
            _ => None,
        };
        if let Some(bitwise) = bitwise {
            let Some(a) = self.as_low_int(h, l) else { return Self::helper(h, Helper::Binary(op), &[l, r]) };
            let r = if l == r { a } else { r };
            let Some(b) = self.as_low_int(h, r) else { return Self::helper(h, Helper::Binary(op), &[l, r]) };
            let v = Self::binary(h, bitwise, a, b);
            let above = match bitwise {
                Binary::ShrU if self.hint(h.pc()) & HINT_FLOAT != 0 => return Ok(h.push(Op::Convert(Convert::UintToFloat, v), Rep::F64)),
                Binary::ShrU => {
                    Self::not_negative(h, v);
                    true
                }
                Binary::And => Self::is_natural(h, a) || Self::is_natural(h, b),
                Binary::Shr => Self::is_natural(h, a),
                _ => false,
            };
            if above {
                h.learn(Fact::NotNegative(v));
            }
            return Ok(v);
        }
        let (a, b) = match (op, self.numbers(h, l, r)) {
            (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Rem, Some(Numbers::Ints(a, b))) => return Ok(Self::int_arith(h, op, a, b)),
            (_, Some(Numbers::Ints(a, b))) => (Self::float(h, a), Self::float(h, b)),
            (_, Some(Numbers::Floats(a, b))) => (a, b),
            (_, None) => return Self::helper(h, Helper::Binary(op), &[l, r]),
        };
        let op = match op {
            BinaryOp::Add => Binary::Add,
            BinaryOp::Sub => Binary::Sub,
            BinaryOp::Mul => Binary::Mul,
            BinaryOp::Div => Binary::Div,
            BinaryOp::Rem => return Ok(Self::quiet(h, Helper::ModF, vec![a, b])),
            _ => return Self::helper(h, Helper::Binary(op), &[a, b]),
        };
        Ok(Self::binary(h, op, a, b))
    }

    /// Whether the `i32` is known not to be below 0.
    fn is_natural(h: &At<'_, 'e, 'p>, v: V) -> bool {
        Self::const_int(h, v).is_some_and(|i| i >= 0) || h.facts().contains(&Fact::NotNegative(v))
    }

    /// Goes back when the `i32` is below 0.
    fn not_negative(h: &mut At<'_, 'e, 'p>, v: V) {
        let zero = Self::int(h, 0);
        let below = Self::is(h, Compare::Lt, v, zero);
        let fs = h.state();
        Self::check(h, below, false, fs, Reason::Int);
    }

    /// Of `i32`s; goes back when the result is none.
    fn int_arith(h: &mut At<'_, 'e, 'p>, op: BinaryOp, a: V, b: V) -> V {
        let (x, y) = (Self::const_int(h, a), Self::const_int(h, b));
        let (from, both) = (Self::is_natural(h, a), Self::is_natural(h, a) && Self::is_natural(h, b));
        let fs = h.state();
        let (v, sign) = match op {
            BinaryOp::Rem => {
                if y.is_none_or(|y| y <= 0) {
                    let zero = Self::int(h, 0);
                    let above = Self::is(h, Compare::Lt, zero, b);
                    Self::check(h, above, true, fs, Reason::Int);
                }
                (Self::binary(h, Binary::Rem, a, b), (!from).then_some(a))
            }
            _ => {
                let how = match op {
                    BinaryOp::Add => Overflowing::Add,
                    BinaryOp::Sub => Overflowing::Sub,
                    _ => Overflowing::Mul,
                };
                let v = h.push(Op::Overflowing(how, a, b, fs), Rep::I32);
                h.note(v, Reason::Int as u32);
                // A product with a positive number is 0 only of 0
                let signs = how == Overflowing::Mul && !both && x.is_none_or(|x| x <= 0) && y.is_none_or(|y| y <= 0);
                (v, signs.then(|| Self::binary(h, Binary::Or, a, b)))
            }
        };
        if let Some(sign) = sign {
            // 0 with a negative operand is -0
            let zero = Self::int(h, 0);
            let is_zero = Self::is(h, Compare::Eq, v, zero);
            let below = h.push(Op::Select(is_zero, sign, zero), Rep::I32);
            let below = Self::is(h, Compare::Lt, below, zero);
            Self::check(h, below, false, fs, Reason::Int);
        }
        if op == BinaryOp::Rem && from || op != BinaryOp::Sub && both {
            h.learn(Fact::NotNegative(v));
        }
        v
    }

    fn compare(&self, h: &mut At<'_, 'e, 'p>, op: CompareOp, l: V, r: V) -> R<V> {
        let (how, turned) = match op {
            CompareOp::Lt => (Compare::Lt, false),
            CompareOp::Le => (Compare::Le, false),
            CompareOp::Gt => (Compare::Lt, true),
            CompareOp::Ge => (Compare::Le, true),
            _ => return Err(Stop::Unsupported),
        };
        if self.is_generic(h) {
            return Self::helper(h, Helper::Compare(op), &[l, r]);
        }
        let Some(Numbers::Ints(a, b) | Numbers::Floats(a, b)) = self.numbers(h, l, r) else { return Self::helper(h, Helper::Compare(op), &[l, r]) };
        let (a, b) = if turned { (b, a) } else { (a, b) };
        Ok(Self::is(h, how, a, b))
    }

    fn strict_equals(&self, h: &mut At<'_, 'e, 'p>, l: V, r: V) -> V {
        let number = |h: &At<'_, 'e, 'p>, v: V| matches!(Self::rep(h, v), Rep::I32 | Rep::F64);
        if !self.is_generic(h)
            && (number(h, l) || number(h, r) || self.is_numeric(h))
            && let Some(Numbers::Ints(a, b) | Numbers::Floats(a, b)) = self.numbers(h, l, r)
        {
            return Self::is(h, Compare::Eq, a, b);
        }
        // What `numbers` tried may stand for them now
        if Self::is_virtual(h, l) || Self::is_virtual(h, r) {
            return Self::flag(h, l == r);
        }
        let plain = Self::plain(h, l) || Self::plain(h, r);
        let (a, b) = (Self::boxed(h, l), Self::boxed(h, r));
        if plain { Self::is(h, Compare::Eq, a, b) } else { Self::js(h, JsNode::Same(a, b), Rep::Bool) }
    }

    fn loose_equals(&self, h: &mut At<'_, 'e, 'p>, l: V, r: V) -> R<V> {
        let nullish = |h: &At<'_, 'e, 'p>, v: V| matches!(Self::const_word(h, v), Some(ValueBits::UNDEFINED | ValueBits::NULL));
        if nullish(h, l) {
            return Ok(Self::nullish(h, r));
        }
        if nullish(h, r) {
            return Ok(Self::nullish(h, l));
        }
        if self.is_numeric(h) || [l, r].iter().all(|&v| matches!(Self::rep(h, v), Rep::I32 | Rep::F64)) {
            return Ok(self.strict_equals(h, l, r));
        }
        if self.has_failed(h) || Self::is_virtual(h, l) || Self::is_virtual(h, r) {
            return Self::helper(h, Helper::LooseEquals, &[l, r]);
        }
        let (a, b) = (Self::boxed(h, l), Self::boxed(h, r));
        let fs = h.state();
        Ok(Self::js(h, JsNode::Equal(a, b, fs), Rep::Bool))
    }

    /// Without the negation.
    fn comparison(&self, h: &mut At<'_, 'e, 'p>, op: CompareOp, l: V, r: V) -> R<V> {
        match op {
            CompareOp::StrictEq => Ok(self.strict_equals(h, l, r)),
            CompareOp::Eq => self.loose_equals(h, l, r),
            _ => self.compare(h, op, l, r),
        }
    }

    // ---- contexts ----

    fn closure_env(h: &mut At<'_, 'e, 'p>, p: V) -> V {
        if let Some(c) = h.facts().iter().find_map(|f| if let Fact::Env(x, c) = f { (*x == p).then_some(*c) } else { None }) {
            return c;
        }
        let call = Self::address(h, FIELD, p, Layout::OBJECT_CALL);
        let env = h.push(Op::Load(Access::WORD, call, Self::off(Layout::FAST_CLOSURE + Layout::CLOSURE_ENV)), Rep::I64);
        let c = Self::js(h, JsNode::BoxContext(env), Rep::Word);
        h.learn(Fact::Env(p, c));
        c
    }

    fn context_up(h: &mut At<'_, 'e, 'p>, c: V, depth: u16) -> V {
        (0..depth).fold(c, |c, _| {
            if let Some(up) = h.facts().iter().find_map(|f| if let Fact::Up(x, up) = f { (*x == c).then_some(*up) } else { None }) {
                return up;
            }
            let p = match Self::node(h, c) {
                Some(JsNode::BoxContext(p)) => p,
                _ => Self::js(h, JsNode::Untag(c), Rep::I64),
            };
            let up = h.push(Op::Load(FIELD, p, Self::off(Layout::ENV_PARENT)), Rep::I64);
            let up = Self::js(h, JsNode::BoxContext(up), Rep::Word);
            h.learn(Fact::Up(c, up));
            up
        })
    }

    fn distinct(h: &mut At<'_, 'e, 'p>, a: V, b: V) {
        if h.facts().iter().any(|f| *f == Fact::Distinct(a, b) || *f == Fact::Distinct(b, a)) {
            return;
        }
        let fs = h.state();
        let same = Self::is(h, Compare::Eq, a, b);
        Self::check(h, same, false, fs, Reason::Shape);
        h.learn(Fact::Distinct(a, b));
    }

    /// Slot `i` of the other contexts something is known of: that they are others is checked, or, where that was wrong before or is likely to be, what
    /// they have is stored and, for a store here, forgotten. It is likely of two that were loaded from closures: these may be made in one scope, or be
    /// one closure that each round of a loop loads anew.
    fn part(&self, h: &mut At<'_, 'e, 'p>, c: V, i: i32, store: bool) -> R<()> {
        let others: Vec<V> = h.places().filter(|x| x.1 == i && x.0 != c).map(|x| x.0).collect();
        let loaded = |h: &mut At<'_, 'e, 'p>, x: V| matches!(Self::node(h, x), Some(JsNode::BoxContext(_)));
        for other in others {
            if !(self.is_generic(h) || loaded(h, c) && loaded(h, other)) {
                Self::distinct(h, other, c);
                continue;
            }
            h.store_now(other, i)?;
            if store {
                h.forget_places(|x, at| (x, at) != (other, i));
            }
        }
        Ok(())
    }

    /// Loads what the loop that starts behind this instruction stores, of contexts that stay the same in it: only a variable whose value is known before a
    /// loop is kept in a register in it, and stored where the loop is left.
    fn load_ahead(&self, h: &mut At<'_, 'e, 'p>) -> R<()> {
        let pc = h.pc();
        for &(head, end) in self.about.loops.iter().filter(|l| l.0 == pc + 1) {
            let insns = || (head..=end).map(|pc| self.f.insn(pc as usize));
            let written: BTreeSet<usize> = (pc..=end).flat_map(|pc| self.about.step(self.f, pc).writes).collect();
            for w in insns().filter(|w| w.op() == Some(Bc::StoreContext) && !written.contains(&w.a().into())) {
                self.load_slot(h, h.get(w.a().into()), Self::slot(w.b()))?;
            }
        }
        Ok(())
    }

    fn slot(slot: u16) -> i32 {
        i32::try_from(u32::from(slot).saturating_sub(j8bytecode::Context::MIN_SLOTS)).expect("a slot")
    }

    fn load_slot(&self, h: &mut At<'_, 'e, 'p>, c: V, i: i32) -> R<V> {
        if let Some(v) = h.pending(c, i) {
            return Ok(v);
        }
        self.part(h, c, i, false)?;
        let cell = Self::js(h, JsNode::ContextCell(c, i.cast_unsigned()), Rep::I64);
        let v = h.push(Op::Load(Access { memory: VARIABLES, ..FIELD }, cell, 0), Rep::Word);
        h.seen(c, i, v);
        Ok(v)
    }

    // ---- objects ----

    fn object(h: &mut At<'_, 'e, 'p>, v: V) -> V {
        if Self::rep(h, v) == Rep::I64 {
            return v;
        }
        if let Some(p) = h.facts().iter().find_map(|f| if let Fact::Object(w, p) = f { (*w == v).then_some(*p) } else { None }) {
            h.refine(v, p);
            return p;
        }
        let fs = h.state();
        let p = Self::js(h, JsNode::CheckObject(v, fs), Rep::I64);
        h.refine(v, p);
        h.learn(Fact::Object(v, p));
        if let Some(c) = h.facts().iter().find_map(|f| if let Fact::Env(w, c) = f { (*w == v).then_some(*c) } else { None }) {
            h.learn(Fact::Env(p, c));
        }
        p
    }

    fn check_shape(&self, h: &mut At<'_, 'e, 'p>, p: V, shape: Option<ShapeKey>) {
        self.check_shape_of(h, p, shape, false);
    }

    /// [`Self::check_shape`] of an object that is a typed array or else none.
    fn check_shape_of(&self, h: &mut At<'_, 'e, 'p>, p: V, shape: Option<ShapeKey>, typed: bool) {
        let fact = Fact::Shape(p, shape.map_or(0, ShapeKey::id), typed);
        if h.facts().contains(&fact) {
            return;
        }
        let fs = h.state();
        self.u.keep(shape);
        Self::js(h, JsNode::CheckShape(p, shape, typed, fs), Rep::None);
        h.learn(fact);
    }

    fn shape_at(&self, h: &mut At<'_, 'e, 'p>, p: V, shape: Option<ShapeKey>, fs: Fs) {
        self.u.keep(shape);
        Self::js(h, JsNode::CheckShape(p, shape, false, fs), Rep::None);
    }

    /// Whether property `slot` of an object of the shape is in the object itself or in the one leaf behind it.
    fn is_flat(shape: Option<ShapeKey>, slot: usize) -> bool {
        slot < Layout::INLINE_PROPS || shape.is_none_or(|s| unsafe { s.shape() }.len() <= Layout::FLAT_PROPS)
    }

    /// The path to property `slot` of an object of the shape in its store, which is not one leaf. The global object's is as it is
    /// now; no other object has more properties under a shape than one node holds.
    fn path(&self, shape: Option<ShapeKey>, slot: usize) -> Option<StorePath> {
        if shape == self.u.realm.global { (self.u.realm.paths)(true, slot) } else { Layout::node_path(slot) }
    }

    /// Whether it can be told where the property lies that `fb` tells of. The store of the global object has as many levels as
    /// its properties once took, which no shape tells.
    fn is_placed(&self, fb: &PropertyFeedback) -> bool {
        let shape = if fb.depth == 0 { fb.shape } else { fb.chain.last().copied() };
        Self::is_flat(shape, fb.slot) || self.path(shape, fb.slot).is_some()
    }

    /// Where property `slot` of the object of the shape is, which `is_placed` was asked of.
    fn place(&self, h: &mut At<'_, 'e, 'p>, p: V, slot: usize, shape: Option<ShapeKey>) -> (V, i32, Access) {
        if Self::is_flat(shape, slot) {
            return Self::cell(h, p, slot);
        }
        let path = self.path(shape, slot).expect("a property that is placed");
        let fs = h.state();
        Self::stored(h, p, &path, fs)
    }

    /// Where the path leads in the store of the object, which goes back when the store has other levels by now.
    fn stored(h: &mut At<'_, 'e, 'p>, p: V, path: &StorePath, fs: Fs) -> (V, i32, Access) {
        let store = Self::address(h, FIELD, p, Layout::OBJECT_STORE);
        let head = h.push(Op::Load(FIELD, store, 0), Rep::I64);
        let want = h.push(Op::Bits(path.head as u64), Rep::I64);
        let same = Self::is(h, Compare::Eq, head, want);
        Self::check(h, same, true, fs, Reason::Shape);
        let p = path.kids.iter().fold(store, |p, &kid| Self::address(h, Access::WORD, p, kid));
        (p, Self::off(path.cell), Access { memory: PROPERTIES, ..Access::WORD })
    }

    /// Where property `slot` of the object is when its store is one leaf: an address and an offset, and how the cell there is read.
    fn cell(h: &mut At<'_, 'e, 'p>, p: V, slot: usize) -> (V, i32, Access) {
        match slot.checked_sub(Layout::INLINE_PROPS) {
            None => (p, Self::off(Layout::OBJECT_INLINE + slot * Layout::CELL), Access { memory: PROPERTIES, ..FIELD }),
            Some(i) => (Self::address(h, FIELD, p, Layout::OBJECT_STORE), Self::off(Layout::STORE_CELLS + i * Layout::CELL), Access { memory: PROPERTIES, ..Access::WORD }),
        }
    }

    /// Property `slot` of the object, whose shape is checked.
    fn property(&self, h: &mut At<'_, 'e, 'p>, p: V, slot: usize, shape: Option<ShapeKey>, name: &str) -> V {
        let v = self.slot_of(h, p, slot, shape);
        Self::not_lazy(h, v, name)
    }

    /// The word in the cell of property `slot` of the object.
    fn slot_of(&self, h: &mut At<'_, 'e, 'p>, p: V, slot: usize, shape: Option<ShapeKey>) -> V {
        let off = Self::off(slot);
        let known = h.facts().iter().find_map(|f| if let Fact::Property(x, o, v) = f { ((*x, *o) == (p, off)).then_some(*v) } else { None });
        known.unwrap_or_else(|| {
            let (base, at, access) = self.place(h, p, slot, shape);
            let v = h.push(Op::Load(access, base, at), Rep::Word);
            h.learn(Fact::Property(p, off, v));
            v
        })
    }

    fn not_lazy(h: &mut At<'_, 'e, 'p>, v: V, name: &str) -> V {
        if Lazy::possible(name) {
            let fs = h.state();
            Self::js(h, JsNode::CheckNotLazy(v, fs), Rep::None);
        }
        v
    }

    /// The prototype of the object, whose shape is checked.
    fn proto(h: &mut At<'_, 'e, 'p>, p: V) -> V {
        if let Some(v) = h.facts().iter().find_map(|f| if let Fact::Proto(x, v) = f { (*x == p).then_some(*v) } else { None }) {
            return v;
        }
        let v = Self::address(h, FIELD, p, Layout::OBJECT_PROTO);
        h.learn(Fact::Proto(p, v));
        v
    }

    /// Goes back unless the address, which may be none, is of an object of the shape: no shape tells whether there is a prototype.
    fn check_proto(&self, h: &mut At<'_, 'e, 'p>, p: V, shape: ShapeKey) {
        if !h.facts().iter().any(|f| matches!(f, Fact::Shape(q, ..) if *q == p)) {
            let fs = h.state();
            let none = Self::is_null(h, p);
            Self::check(h, none, false, fs, Reason::Shape);
        }
        self.check_shape(h, p, Some(shape));
    }

    /// The property found along the prototypes from `p` on.
    fn proto_load(&self, h: &mut At<'_, 'e, 'p>, p: V, fb: &PropertyFeedback, name: &str) -> V {
        let holder = self.holder(h, p, fb);
        self.property(h, holder, fb.slot, fb.chain.last().copied(), name)
    }

    /// The last of the prototypes from `p` on, which has the property.
    fn holder(&self, h: &mut At<'_, 'e, 'p>, mut p: V, fb: &PropertyFeedback) -> V {
        for (i, &s) in fb.chain.iter().enumerate() {
            self.check_proto(h, p, s);
            if i + 1 < fb.chain.len() {
                p = Self::proto(h, p);
            }
        }
        p
    }

    fn generic_get(&self, h: &mut At<'_, 'e, 'p>, obj: V, name: usize) -> R<V> {
        if self.u.log {
            std::eprintln!("j8jit: generic get {} at {:?}@{}", self.f.name(name), self.f.id(), h.pc());
        }
        let (f, k, pc) = (self.f.id(), Self::number_of(name)?, h.pc());
        // What was loaded for a call is loaded again when the call was expected to be another: no getter may run for it
        let again = self.f.insn(pc as usize).op() == Some(Bc::CallNamed) && !self.is_generic(h);
        let what = if again { Helper::PeekNamed(f, k, pc) } else { Helper::GetNamed(f, k, pc) };
        if !Self::is_virtual(h, obj)
            && let Some((ways, _)) = self.ways(pc, self.f.name(name))
        {
            return Self::runs(h, &[obj], Rep::Word, |args, fs| JsNode::Found(args[0], Box::new(ways), what, fs));
        }
        Self::helper(h, what, &[obj])
    }

    fn number_of(i: usize) -> R<u32> {
        u32::try_from(i).map_err(|_| Stop::Unsupported)
    }

    fn get_named(&self, h: &mut At<'_, 'e, 'p>, mut obj: V, name: usize) -> R<V> {
        let pc = h.pc() as usize;
        let key = self.f.name(name);
        let fb = self.f.property(pc);
        if self.is_generic(h) {
            return self.generic_get(h, obj, name);
        }
        match h.object(obj) {
            Some((Made::Array, elements)) if key == "length" => {
                let n = i32::try_from(elements.len()).map_err(|_| Stop::Unsupported)?;
                return Ok(Self::int(h, n));
            }
            // It is looked up right after the iterator was made
            Some((Made::Iterator, _)) if key == "next" => return Ok(h.create(Made::Next, vec![])),
            Some((Made::Array | Made::Iterator | Made::Next, _)) => obj = h.real(obj)?,
            _ => {}
        }
        if let Some((&Made::Shape(shape), fields)) = h.object(obj) {
            if let Some(i) = shape.and_then(|s| unsafe { s.shape() }.find(key)) {
                return Ok(fields[1 + i]);
            }
            let proto = fields[0];
            return match fb.filter(|fb| fb.depth >= 1 && fb.shape == shape && fb.called.is_none() && !fb.typed && self.is_placed(fb)) {
                Some(fb) => Ok(self.proto_load(h, proto, &fb, key)),
                None => self.generic_get(h, obj, name),
            };
        }
        let usable = |fb: &PropertyFeedback| fb.to.is_none() && fb.called.is_none() && (fb.shape.is_some() || fb.depth >= 1) && self.is_placed(fb);
        match self.f.string_property(pc) {
            Some(StringFeedback::Length) => return Ok(Self::string_length(h, obj)),
            Some(StringFeedback::Proto(fb)) if usable(&fb) => return Ok(self.string_proto_load(h, obj, &fb, key)),
            Some(StringFeedback::Proto(_)) => return self.generic_get(h, obj, name),
            None => {}
        }
        if key == "length" && self.f.is_array_length(pc) {
            let p = Self::object(h, obj);
            let fs = h.state();
            let n = Self::js(h, JsNode::ArrayLength(p, fs), Rep::I32);
            h.learn(Fact::NotNegative(n));
            return Ok(n);
        }
        if let Some((ways, true)) = self.ways(h.pc(), key).filter(|(ways, _)| ways.shapes.len() > 1) {
            let p = Self::object(h, obj);
            let fs = h.state();
            return Ok(Self::js(h, JsNode::FoundIn(p, Box::new(ways), fs), Rep::Word));
        }
        let Some(fb) = fb.filter(usable) else { return self.generic_get(h, obj, name) };
        let p = Self::object(h, obj);
        self.check_shape_of(h, p, fb.shape, fb.typed);
        if fb.depth == 0 {
            return Ok(self.property(h, p, fb.slot, fb.shape, key));
        }
        let proto = Self::proto(h, p);
        Ok(self.proto_load(h, proto, &fb, key))
    }

    fn string_length(h: &mut At<'_, 'e, 'p>, obj: V) -> V {
        let obj = Self::boxed(h, obj);
        let fs = h.state();
        let p = Self::js(h, JsNode::CheckString(obj, fs), Rep::I64);
        let n = h.push(Op::Load(Access { bytes: 4, memory: Memory::NONE, ..FIELD }, p, Self::off(Layout::STR_UNITS)), Rep::I32);
        // Its use of 32 bits
        let zero = Self::int(h, 0);
        let below = Self::is(h, Compare::Lt, n, zero);
        Self::check(h, below, false, fs, Reason::Shape);
        n
    }

    fn string_proto_load(&self, h: &mut At<'_, 'e, 'p>, obj: V, fb: &PropertyFeedback, name: &str) -> V {
        let obj = Self::boxed(h, obj);
        let fs = h.state();
        Self::js(h, JsNode::CheckString(obj, fs), Rep::I64);
        let proto = self.realm(h, Shared::STRING_PROTO);
        self.check_shape(h, proto, fb.shape);
        if fb.depth == 0 {
            return self.property(h, proto, fb.slot, fb.shape, name);
        }
        let next = Self::proto(h, proto);
        self.proto_load(h, next, fb, name)
    }

    fn set_named(&self, h: &mut At<'_, 'e, 'p>, mut obj: V, name: usize, v: V, store: Store) -> R<()> {
        if let Some((Made::Array | Made::Iterator | Made::Next, _)) = h.object(obj) {
            obj = h.real(obj)?;
        }
        let fb = self.f.property(h.pc() as usize).filter(|fb| !self.is_generic(h) && fb.called.is_none() && !fb.typed);
        match (h.object(obj), &fb) {
            (Some((&Made::Shape(shape), fields)), Some(fb)) if shape == fb.shape => {
                let mut fields = fields.to_vec();
                let known = match fb.to {
                    Some(to) if 1 + fb.slot == fields.len() && (store == Store::Define || self.is_unknown_to(h, fields[0], fb)) => {
                        self.u.keep(Some(to));
                        fields.push(v);
                        Some(to)
                    }
                    None if 1 + fb.slot < fields.len() => {
                        fields[1 + fb.slot] = v;
                        shape
                    }
                    _ => return self.generic_set(h, obj, name, v, store),
                };
                if h.change(obj, Made::Shape(known), fields)? {
                    return Ok(());
                }
                self.generic_set(h, obj, name, v, store)
            }
            (None, Some(fb)) if fb.to.is_none() && fb.shape.is_some() && self.is_placed(fb) => {
                let p = Self::object(h, obj);
                self.check_shape(h, p, fb.shape);
                self.store_slot(h, p, fb, v)
            }
            _ => self.generic_set(h, obj, name, v, store),
        }
    }

    /// Goes back unless `key` is the private name with this number.
    fn check_private(h: &mut At<'_, 'e, 'p>, key: V, id: u64) {
        let fact = Fact::Private(key, id);
        if !h.facts().contains(&fact) {
            let fs = h.state();
            Self::js(h, JsNode::CheckPrivate(key, id, fs), Rep::None);
            h.learn(fact);
        }
    }

    /// What the access to `obj` under a private name goes by, unless it is left to the runtime.
    fn private(&self, h: &mut At<'_, 'e, 'p>, obj: V, key: V) -> R<Option<PropertyFeedback>> {
        if let Some((Made::Array | Made::Iterator | Made::Next, _)) = h.object(obj) {
            return Ok(None);
        }
        let Some((id, fb)) = self.f.private(h.pc() as usize).filter(|(_, fb)| !self.is_generic(h) && self.is_placed(fb)) else { return Ok(None) };
        let known = match h.object(obj) {
            Some((&Made::Shape(shape), fields)) => shape == fb.shape && if fb.to.is_some() { 1 + fb.slot == fields.len() } else { 1 + fb.slot < fields.len() },
            _ => fb.to.is_none(),
        };
        if known {
            Self::check_private(h, key, id);
        }
        Ok(known.then_some(fb))
    }

    fn get_private(&self, h: &mut At<'_, 'e, 'p>, obj: V, key: V) -> R<V> {
        let Some(fb) = self.private(h, obj, key)? else {
            return Self::helper(h, Helper::GetPrivate(self.f.id(), h.pc()), &[obj, key]);
        };
        if let Some((_, fields)) = h.object(obj) {
            return Ok(fields[1 + fb.slot]);
        }
        let p = Self::object(h, obj);
        self.check_shape(h, p, fb.shape);
        Ok(self.slot_of(h, p, fb.slot, fb.shape))
    }

    /// Stores what the object has under a private name, or gives it that.
    fn set_private(&self, h: &mut At<'_, 'e, 'p>, obj: V, key: V, v: V, define: bool) -> R<()> {
        if let Some(fb) = self.private(h, obj, key)? {
            if let Some((&Made::Shape(shape), fields)) = h.object(obj) {
                let mut fields = fields.to_vec();
                if fb.to.is_some() {
                    self.u.keep(fb.to);
                    fields.push(v);
                } else {
                    fields[1 + fb.slot] = v;
                }
                if h.change(obj, Made::Shape(fb.to.or(shape)), fields)? {
                    return Ok(());
                }
            } else {
                let p = Self::object(h, obj);
                self.check_shape(h, p, fb.shape);
                return self.store_slot(h, p, &fb, v);
            }
        }
        Self::helper(h, Helper::SetPrivate(self.f.id(), h.pc(), define), &[obj, key, v])?;
        Ok(())
    }

    /// Stores in the property of the object that `fb` tells of, whose shape is checked.
    fn store_slot(&self, h: &mut At<'_, 'e, 'p>, p: V, fb: &PropertyFeedback, v: V) -> R<()> {
        let v = h.real(v)?;
        let (base, at, _) = self.place(h, p, fb.slot, fb.shape);
        Self::js(h, JsNode::StoreCell(base, at, v, PROPERTIES), Rep::None);
        h.forget(|f| !matches!(f, Fact::Property(..)));
        if fb.shape == self.u.realm.global {
            Self::global_stored(h);
        }
        Ok(())
    }

    /// Whether, as was seen, no prototype from `p` on has the property that is added: one could have a setter for it.
    fn is_unknown_to(&self, h: &mut At<'_, 'e, 'p>, mut p: V, fb: &PropertyFeedback) -> bool {
        for &s in &fb.chain {
            self.check_proto(h, p, s);
            p = Self::proto(h, p);
        }
        if !fb.chain.is_empty() && !h.facts().contains(&Fact::Null(p)) {
            let fs = h.state();
            let none = Self::is_null(h, p);
            Self::check(h, none, true, fs, Reason::Shape);
            h.learn(Fact::Null(p));
        }
        !fb.chain.is_empty()
    }

    fn generic_set(&self, h: &mut At<'_, 'e, 'p>, obj: V, name: usize, v: V, store: Store) -> R<()> {
        if self.u.log {
            std::eprintln!("j8jit: generic set {} at {:?}@{}", self.f.name(name), self.f.id(), h.pc());
        }
        Self::helper(h, Helper::SetNamed(self.f.id(), Self::number_of(name)?, h.pc(), store), &[obj, v])?;
        Ok(())
    }

    fn object_literal(&self, h: &mut At<'_, 'e, 'p>, k: usize) -> R<V> {
        let Some(Constant::Object(b)) = self.f.constant(k) else { return Err(Stop::Unsupported) };
        let shape = self.f.literal_shape(k).filter(|_| !b.properties.is_empty());
        let simple = |v: &Option<LiteralValue>| matches!(v, None | Some(LiteralValue::Number(_) | LiteralValue::Bool(_) | LiteralValue::Null | LiteralValue::Undefined));
        if !b.properties.iter().all(|(_, v)| simple(v)) || (!b.properties.is_empty() && shape.is_none()) {
            return Ok(Self::quiet(h, Helper::ObjectLiteral(self.f.id(), Self::number_of(k)?), vec![]));
        }
        self.u.keep(shape);
        let mut fields = vec![self.realm(h, Shared::OBJECT_PROTO)];
        for (_, v) in &b.properties {
            fields.push(match v {
                Some(LiteralValue::Number(x)) => Self::number(h, *x),
                Some(LiteralValue::Bool(x)) => Self::word(h, if *x { ValueBits::TRUE } else { ValueBits::FALSE }),
                Some(LiteralValue::Null) => Self::word(h, ValueBits::NULL),
                _ => Self::undefined(h),
            });
        }
        Ok(h.create(Made::Shape(shape), fields))
    }

    /// The constant `k` as a value: numbers as such, short strings from the context's tables.
    fn pool(&self, h: &mut At<'_, 'e, 'p>, k: usize) -> R<V> {
        let unit = match self.f.constant(k) {
            Some(Constant::Number(x)) => return Ok(Self::number(h, *x)),
            Some(Constant::String(s)) if s.len() <= 1 => Some(s.as_bytes().first().copied()),
            Some(Constant::Utf16(u)) if u.len() <= 1 => match u.first().map(|&x| u8::try_from(x)) {
                None => Some(None),
                Some(Ok(x)) => Some(Some(x)),
                Some(Err(_)) => None,
            },
            Some(Constant::String(_) | Constant::Utf16(_) | Constant::BigInt(_)) => None,
            _ => return Err(Stop::Unsupported),
        };
        let p = match unit {
            Some(None) => self.realm(h, Shared::EMPTY),
            Some(Some(x)) if x < 128 => {
                let chars = self.realm(h, Shared::CHARS);
                h.push(Op::Load(FIELD, chars, i32::from(x) * 8), Rep::I64)
            }
            _ => return Ok(Self::quiet(h, Helper::Constant(self.f.id(), Self::number_of(k)?), vec![])),
        };
        Ok(Self::string(h, p))
    }

    // ---- calls ----

    /// What `next` of a built-in iterator gives, in an object that is not made unless somebody keeps it.
    fn next(&self, h: &mut At<'_, 'e, 'p>, base: usize, native: u64, string: bool) -> R<V> {
        let callee = Self::object(h, h.get(base));
        let fs = h.state();
        Self::js(h, JsNode::CheckNative(callee, native, fs), Rep::None);
        Self::object(h, h.get(base + 1));
        let next = Self::helper(h, Helper::Next(string), &[h.get(base + 1)])?;
        Ok(self.result(h, next))
    }

    /// The object for what `next` came to, `UNINIT` at the end.
    fn result(&self, h: &mut At<'_, 'e, 'p>, next: V) -> V {
        let done = Self::is_word(h, next, ValueBits::UNINIT);
        let none = Self::undefined(h);
        let value = h.push(Op::Select(done, none, next), Rep::Word);
        let proto = self.realm(h, Shared::OBJECT_PROTO);
        self.u.keep(self.u.realm.result);
        h.create(Made::Shape(self.u.realm.result), vec![proto, value, done])
    }

    /// The iterator of `v`: of an ordinary array, one that is not made.
    fn iterator(&self, h: &mut At<'_, 'e, 'p>, v: V) -> R<V> {
        if self.is_generic(h) || self.u.realm.result.is_none() {
            return Self::helper(h, Helper::Iterator, &[v]);
        }
        let v = h.real(v)?;
        let fs = h.state();
        let plain = Self::js(h, JsNode::Call(Helper::PlainArray, vec![v], Some(fs)), Rep::Bool);
        Self::check(h, plain, true, fs, Reason::Shape);
        let start = Self::int(h, 0);
        Ok(h.create(Made::Iterator, vec![v, start]))
    }

    /// The next step of an iterator that is not made; `None` when it is, or what is called is something else.
    fn step_array(&self, h: &mut At<'_, 'e, 'p>, callee: V, iterator: V) -> R<Option<V>> {
        let (Some((Made::Next, _)), Some((Made::Iterator, fields))) = (h.object(callee), h.object(iterator)) else { return Ok(None) };
        let (array, index) = (fields[0], fields[1]);
        let next = Self::helper(h, Helper::Step, &[array, index])?;
        let result = self.result(h, next);
        let one = Self::int(h, 1);
        // Nobody asks again behind the end
        let index = Self::binary(h, Binary::Add, index, one);
        h.set_field(iterator, 1, index)?;
        Ok(Some(result))
    }

    fn call(&self, h: &mut At<'_, 'e, 'p>, base: usize, args: usize, dest: usize) -> R<Flow<'e, 'p>> {
        let pc = h.pc();
        if args == 0
            && let Some(v) = self.step_array(h, h.get(base), h.get(base + 1))?
        {
            h.set(dest, v);
            return Ok(Flow::Next);
        }
        if let Some((Made::Next, _)) = h.object(h.get(base)) {
            h.real(h.get(base))?;
        }
        if !self.is_generic(h) {
            if args == 0
                && self.u.realm.result.is_some()
                && let CallSeen::Native(native) = self.f.call(pc as usize)
                && let Some(i) = self.u.realm.nexts.iter().position(|&n| n == Some(native as u64))
            {
                let v = self.next(h, base, native as u64, i == 1)?;
                h.set(dest, v);
                return Ok(Flow::Next);
            }
            if let Some(d) = self.known_direct(pc, args) {
                let native = Self::object(h, h.get(base));
                let fs = h.state();
                Self::js(h, JsNode::CheckNative(native, d.native, fs), Rep::None);
                if d.inline == Some(FastInline::Imul)
                    && let Some(a) = self.as_low_int(h, h.get(base + 2))
                    && let Some(b) = self.as_low_int(h, h.get(base + 3))
                {
                    let v = Self::binary(h, Binary::Mul, a, b);
                    h.set(dest, v);
                    return Ok(Flow::Next);
                }
                let what = if d.inline == Some(FastInline::Push) && d.arity == 1 { Helper::InlinePush(d.index) } else { Helper::Direct(d.index, d.out) };
                return Self::call_helper(h, what, base, args, dest);
            }
            if let Some(tf) = self.known_target(pc) {
                self.u.seen.borrow_mut().codes.push(tf.id());
                let words = (base..base + 2 + args).map(|r| h.get(r)).collect();
                if let Some(flow) = self.call_known(h, tf, words, dest)? {
                    return Ok(flow);
                }
            }
        }
        Self::call_helper(h, Helper::Call, base, args, dest)
    }

    /// Calls `tf`, which the first of `words` is taken for: goes into it, or to its machine code. `None` when neither can be.
    fn call_known(&self, h: &mut At<'_, 'e, 'p>, tf: JitFunction<'e>, mut words: Vec<V>, dest: usize) -> R<Option<Flow<'e, 'p>>> {
        let args = words.len() - 2;
        let inner = if tf.plain() || tf.takes_rest() { self.inlined(h, tf, args, false) } else { None };
        if !(tf.plain() || inner.is_some()) || tf.class_constructor() {
            return Ok(None);
        }
        let Some(this) = self.receiver(h, tf, words[1]) else { return Ok(None) };
        words[0] = Self::checked_callee(h, words[0], tf.id());
        words[1] = this;
        if let Some(callee) = inner {
            return Ok(Some(Flow::Inline { callee, args: words, ret: dest }));
        }
        if args > NATIVE_ARGS && tf.params() > NATIVE_ARGS {
            return Ok(None);
        }
        let taken = 2 + tf.params().clamp(REGISTER_ARGS, NATIVE_ARGS);
        words.truncate(taken);
        while taken > 2 + REGISTER_ARGS && words.len() < taken {
            words.push(Self::undefined(h));
        }
        self.call_jit(h, tf.id(), &words, dest)?;
        Ok(Some(Flow::Next))
    }

    /// The element of an array that is not made.
    fn element_of(h: &At<'_, 'e, 'p>, array: V, index: V) -> Option<V> {
        let Some((Made::Array, elements)) = h.object(array) else { return None };
        elements.get(usize::try_from(Self::const_int(h, index)?).ok()?).copied()
    }

    /// A call with an array spread behind the other arguments: of one that is not made, its elements are the arguments.
    fn call_spread(&self, h: &mut At<'_, 'e, 'p>, base: usize, args: usize, dest: usize) -> R<Flow<'e, 'p>> {
        if !self.is_generic(h)
            && let Some((Made::Array, elements)) = h.object(h.get(base + 1 + args))
            && let Some(tf) = self.known_target(h.pc())
        {
            let elements = elements.to_vec();
            let fs = h.state();
            let plain = Self::js(h, JsNode::Call(Helper::PlainArrays, vec![], Some(fs)), Rep::Bool);
            Self::check(h, plain, true, fs, Reason::Shape);
            self.u.seen.borrow_mut().codes.push(tf.id());
            let words = (base..base + 1 + args).map(|r| h.get(r)).chain(elements).collect();
            if let Some(flow) = self.call_known(h, tf, words, dest)? {
                return Ok(flow);
            }
        }
        Self::call_helper(h, Helper::CallSpread, base, args, dest)
    }

    /// Has the runtime call what is in the registers from `base` on.
    fn call_helper(h: &mut At<'_, 'e, 'p>, what: Helper, base: usize, args: usize, dest: usize) -> R<Flow<'e, 'p>> {
        if args + 2 > ARGS_WORDS {
            return Err(Stop::Unsupported);
        }
        let words: Vec<V> = (base..base + 2 + args).map(|r| h.get(r)).collect();
        let v = Self::helper(h, what, &words)?;
        h.set(dest, v);
        Ok(Flow::Next)
    }

    fn call_jit(&self, h: &mut At<'_, 'e, 'p>, f: FuncId, words: &[V], dest: usize) -> R<()> {
        words.iter().try_for_each(|&a| h.real(a).map(|_| ()))?;
        let words = words.iter().map(|&a| h.latest(a)).collect();
        h.flush()?;
        let fs = h.state();
        let raw = Self::js(h, JsNode::CallJit(f, 0, words, fs), Rep::Word);
        Self::forget(h);
        let v = Self::js(h, JsNode::Plain(raw), Rep::Word);
        h.set(dest, v);
        if self.wants_int(h.pc(), dest) {
            let fs = h.state_after();
            let i = Self::js(h, JsNode::UnboxInt(v, fs), Rep::I32);
            h.set(dest, i);
        }
        Ok(())
    }

    fn known_direct(&self, pc: u32, args: usize) -> Option<Direct> {
        self.direct(self.f.call(pc as usize), args)
    }

    /// The function without a frame for what was seen to be called.
    fn direct(&self, seen: CallSeen, args: usize) -> Option<Direct> {
        let CallSeen::Native(native) = seen else { return None };
        self.u.realm.directs.iter().copied().find(|d| d.native == native as u64 && usize::from(d.arity) == args)
    }

    fn known_target(&self, pc: u32) -> Option<JitFunction<'e>> {
        self.target(self.f.call(pc as usize))
    }

    fn target(&self, seen: CallSeen) -> Option<JitFunction<'e>> {
        let CallSeen::Function(t) = seen else { return None };
        self.u.exe.jit_live_function(t).filter(|t| !t.is_empty())
    }

    /// The address of the callee, checked to be the function `t`.
    fn checked_callee(h: &mut At<'_, 'e, 'p>, callee: V, t: FuncId) -> V {
        if let Some(JsNode::Global(Global { expect, .. }, ..)) = h.node_mut(callee)
            && expect.is_none_or(|x| x == t)
        {
            *expect = Some(t);
            let p = Self::js(h, JsNode::Untag(callee), Rep::I64);
            h.refine(callee, p);
            h.learn(Fact::Object(callee, p));
            h.learn(Fact::Func(p, t));
            return p;
        }
        let p = Self::object(h, callee);
        if !h.facts().contains(&Fact::Func(p, t)) {
            let fs = h.state();
            Self::js(h, JsNode::CheckFunc(p, t, fs), Rep::None);
            h.learn(Fact::Func(p, t));
        }
        p
    }

    /// What `tf` finds as its receiver. A sloppy function gets the global object for an undefined one, and an object as it is;
    /// for a primitive, which each call wraps, the code is left, and compiled again with the general call.
    fn receiver(&self, h: &mut At<'_, 'e, 'p>, tf: JitFunction<'_>, this: V) -> Option<V> {
        const NONE: [u64; 2] = [ValueBits::UNDEFINED, ValueBits::NULL];
        if !tf.wraps_this() || Self::rep(h, this) == Rep::I64 || Self::is_virtual(h, this) {
            return Some(this);
        }
        match Self::const_word(h, this) {
            Some(w) => return NONE.contains(&w).then(|| self.realm(h, Shared::GLOBAL)),
            None if Self::rep(h, this) != Rep::Word => return None,
            None => {}
        }
        let Some(none) = Self::entered_as(h, this).filter(|w| NONE.contains(w)) else { return Some(Self::object(h, this)) };
        let fs = h.state();
        let same = Self::is_word(h, this, none);
        Self::check(h, same, true, fs, Reason::Shape);
        Some(self.realm(h, Shared::GLOBAL))
    }

    /// Whether what the call at `pc` leaves in `dest` is worth a guess that it is an `i32`: arithmetic that has seen nothing else takes it. A wrong
    /// guess costs a compilation, at each call anew.
    fn wants_int(&self, pc: u32, dest: usize) -> bool {
        const FAR: u32 = 16;
        let other = |pc: u32| self.hint(pc) & (HINT_FLOAT | HINT_GENERIC) != 0;
        if other(pc + 1) {
            return false;
        }
        let mut at = dest;
        for pc in (pc + 1..=pc + FAR).take_while(|&pc| (pc as usize) < self.f.len()) {
            let w = self.f.insn(pc as usize);
            let Some(op) = w.op() else { return false };
            let spec = op.spec();
            let [p, q, r] = spec.args();
            let branch = spec.fmt() == Fmt::B;
            let (first, second) = if branch { (p, q) } else { (q, r) };
            if first == Arg::Reg && usize::from(w.a()) == at || second == Arg::Reg && usize::from(w.b()) == at {
                if op == Bc::Mov {
                    at = w.d().into();
                    continue;
                }
                return matches!(spec.feedback(), FeedbackKind::TypeHistory) && !other(pc);
            }
            if branch || p == Arg::Reg && usize::from(w.d()) == at {
                return false;
            }
        }
        false
    }

    /// `tf` to go into, when it may be.
    fn inlined(&self, h: &At<'_, 'e, 'p>, tf: JitFunction<'e>, args: usize, construct: bool) -> Option<Self> {
        /// The size of a graph past which no more is built into it: compiling takes longer than in proportion to the size, and is done again after every
        /// wrong guess.
        const TOTAL: usize = 500;
        let rest = if tf.takes_rest() { args.saturating_sub(tf.params()) } else { 0 };
        let callee = Self { u: self.u, f: tf, about: self.u.about(tf), argc: args.try_into().ok(), construct, rest, within: None, ran: tf.has_run(), entered: Cell::new(false) };
        let size: usize = h.graph().blocks().map(|(_, b)| b.insts().len()).sum();
        (size <= TOTAL && self.hint(h.pc()) & HINT_NO_INLINE == 0 && callee.about.ok && h.may_inline(&callee)).then_some(callee)
    }

    fn construct(&self, h: &mut At<'_, 'e, 'p>, base: usize, args: usize, dest: usize) -> R<Flow<'e, 'p>> {
        let (callee, target) = (h.get(base), h.get(base + 1));
        if callee == target
            && self.hint(h.pc()) & (HINT_GENERIC | HINT_NO_INLINE) == 0
            && let Some(tf) = self.known_target(h.pc())
        {
            self.u.seen.borrow_mut().codes.push(tf.id());
            let prototype = tf.prototype().filter(|fb| fb.depth == 0 && fb.to.is_none() && fb.shape.is_some() && self.is_placed(fb));
            if (tf.constructs() || tf.class_constructor())
                && !tf.derived()
                && (tf.registers_only() || tf.takes_rest())
                && let Some(fb) = prototype
                && let Some(inner) = self.inlined(h, tf, args, true)
            {
                let p = Self::checked_callee(h, callee, tf.id());
                self.check_shape(h, p, fb.shape);
                let proto = self.property(h, p, fb.slot, fb.shape, "prototype");
                let proto = Self::object(h, proto);
                let this = h.create(Made::Shape(None), vec![proto]);
                let given = (0..args).map(|i| h.get(base + 2 + i));
                let words = [p, this].into_iter().chain(given).chain([p, this]).collect();
                return Ok(Flow::Inline { callee: inner, args: words, ret: dest });
            }
        }
        Self::call_helper(h, Helper::Construct, base, args, dest)
    }

    // ---- globals ----

    /// Where the global that the instruction names lies, by its feedback: an address and an offset, and whether it can be written.
    fn global_cell(&self, h: &mut At<'_, 'e, 'p>) -> R<Option<(V, i32, bool)>> {
        let Some(fb) = self.f.global(h.pc() as usize).filter(|fb| fb.getter.is_none() && !self.is_generic(h)) else { return Ok(None) };
        let cell = match fb.binding {
            Some(i) => {
                if self.u.binds_script() {
                    h.flush()?;
                }
                self.binding(h, &fb, i).map(|cell| (cell, 0))
            }
            None => {
                let fs = h.state();
                self.global_property(h, &fb, fs).map(|(base, off, _)| (base, off))
            }
        };
        Ok(cell.map(|(base, off)| (base, off, fb.writable)))
    }

    /// The cell of a script's binding, slot `i` of the environment that the property `fb` tells of holds.
    fn binding(&self, h: &mut At<'_, 'e, 'p>, fb: &GlobalFeedback, i: u32) -> Option<V> {
        let known = self.u.seen.borrow().bindings.get(&fb.slot).copied();
        if known.is_some() {
            return known;
        }
        // Of an old shape the check would fail each time
        if fb.scope != self.u.realm.scope {
            return None;
        }
        let cell = h.early(|h, fs| {
            let (base, off, access) = self.global_property(h, fb, fs)?;
            let env = h.push(Op::Load(access, base, off), Rep::Word);
            Some(Self::js(h, JsNode::ContextCell(env, i), Rep::I64))
        })??;
        self.u.seen.borrow_mut().bindings.insert(fb.slot, cell);
        Some(cell)
    }

    /// Where the property that `fb` tells of lies. The shapes of the objects that hold globals are checked.
    fn global_property(&self, h: &mut At<'_, 'e, 'p>, fb: &GlobalFeedback, fs: Fs) -> Option<(V, i32, Access)> {
        let path = if fb.slot < Layout::INLINE_PROPS { None } else { Some((self.u.realm.paths)(fb.global.is_some(), fb.slot)?) };
        let mut holder = self.realm(h, Shared::SCRIPT_SCOPE);
        self.shape_at(h, holder, fb.scope, fs);
        if fb.global.is_some() {
            holder = self.realm(h, Shared::GLOBAL);
            self.shape_at(h, holder, fb.global, fs);
        }
        Some(match path {
            Some(path) => Self::stored(h, holder, &path, fs),
            None => Self::cell(h, holder, fb.slot),
        })
    }

    fn global_stored(h: &mut At<'_, 'e, 'p>) {
        Self::js(h, JsNode::GlobalStored, Rep::None);
        Self::forget_globals(h);
    }

    fn store_global(&self, h: &mut At<'_, 'e, 'p>, name: usize, v: V) -> R<()> {
        let v = h.real(v)?;
        let Some((base, off, true)) = self.global_cell(h)? else {
            // A setter may run, or the store be to a binding that keeps something else
            Self::helper(h, Helper::StoreGlobal(self.f.id(), h.pc()), &[v])?;
            return Ok(());
        };
        let binding = self.f.global(h.pc() as usize).is_some_and(|g| g.binding.is_some());
        Self::js(h, JsNode::StoreCell(base, off, v, if binding { VARIABLES } else { PROPERTIES }), Rep::None);
        h.forget(|f| !matches!(f, Fact::Property(..)));
        if binding {
            if self.u.binds_script() {
                h.forget_places(|_, _| false);
            }
            // Nothing keeps a value of it past this
            Self::forget_globals(h);
        } else {
            Self::global_stored(h);
        }
        h.learn(Fact::Global(self.f.id().0, name, v));
        Ok(())
    }

    fn global(&self, h: &mut At<'_, 'e, 'p>, name: usize, inside_typeof: bool) -> R<V> {
        let (id, pc) = (self.f.id(), h.pc());
        if !self.is_generic(h) {
            if let Some(v) = h.facts().iter().find_map(|f| if let Fact::Global(func, k, v) = f { ((*func, *k) == (id.0, name)).then_some(*v) } else { None }) {
                return Ok(v);
            }
            // A cached value is good until some global is stored or something unknown runs: in a function that stores this one
            // or constructs what is not a script's, never for long. Of a script's binding none is kept, as the top level of the script stores it too.
            let fb = self.f.global(pc as usize);
            let bound = fb.as_ref().is_some_and(|g| g.binding.is_some());
            let getter = fb.as_ref().is_some_and(|g| g.getter.is_some());
            if !inside_typeof && !bound && !getter && !self.about.stores.contains(self.f.name(name)) && (fb.is_none() || !self.about.constructs) {
                if self.u.binds_script() {
                    h.flush()?;
                }
                let fs = h.state();
                // One nothing is known of may be a script's binding, which is stored as a variable
                let memory = if fb.is_some() { GLOBALS } else { GLOBALS.and(VARIABLES) };
                let v = Self::js(h, JsNode::Global(Global { func: id, pc, expect: None }, (0, 0), memory, fs), Rep::Word);
                h.learn(Fact::Global(id.0, name, v));
                return Ok(v);
            }
        }
        if !inside_typeof && let Some((base, off, _)) = self.global_cell(h)? {
            let v = h.push(Op::Load(Access::WORD, base, off), Rep::Word);
            return Ok(Self::not_lazy(h, v, self.f.name(name)));
        }
        if self.u.log {
            std::eprintln!("global {} slow (feedback {})", self.f.name(name), self.f.global(pc as usize).is_some());
        }
        Self::helper(h, Helper::LoadGlobal(id, pc, inside_typeof), &[])
    }

    // ---- instructions ----

    fn insn(&self, h: &mut At<'_, 'e, 'p>) -> R<Flow<'e, 'p>> {
        let pc = h.pc();
        let w = self.f.insn(pc as usize);
        let op = w.op().ok_or(Stop::Unsupported)?;
        if self.ran && self.f.is_unrun(pc as usize) && self.hint(pc) & HINT_SEEN == 0 {
            self.u.seen.borrow_mut().unrun.insert((self.f.id(), pc));
            return Err(Stop::Unsupported);
        }
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let to = About::at(pc, w.off().into());
        // Goes there when the flag is `on`
        let branch = |flag: V, on: bool| if on { Flow::Branch(flag, to, pc + 1) } else { Flow::Branch(flag, pc + 1, to) };
        let v = match op {
            Bc::Mov => h.get(a),
            Bc::LoadInt => {
                let i = w.imm32().cast_signed();
                let v = Self::int(h, i);
                // Also of what a loop makes of it
                if i >= 0 {
                    h.learn(Fact::NotNegative(v));
                }
                v
            }
            Bc::LoadConst => self.pool(h, w.imm32() as usize)?,
            Bc::LoadUndefined => Self::undefined(h),
            Bc::LoadNull => Self::word(h, ValueBits::NULL),
            Bc::LoadTrue => Self::word(h, ValueBits::TRUE),
            Bc::LoadFalse => Self::word(h, ValueBits::FALSE),
            Bc::LoadHole => Self::word(h, ValueBits::UNINIT),
            Bc::Add if self.is_generic(h) => Self::helper(h, Helper::Concat, &[h.get(a), h.get(b)])?,
            Bc::Exp => Self::helper(h, Helper::Binary(BinaryOp::Exp), &[h.get(a), h.get(b)])?,
            Bc::Add | Bc::Sub | Bc::Mul | Bc::Div | Bc::Mod | Bc::And | Bc::Or | Bc::Xor | Bc::Shl | Bc::Sar | Bc::Shr => {
                self.arith(h, Self::binary_op(op).ok_or(Stop::Unsupported)?, h.get(a), h.get(b))?
            }
            // `++` and `--` of what is no number: `ToNumeric` first, so that it is never a concatenation, and a BigInt stays one
            Bc::AddImm if self.is_generic(h) => Self::helper(h, Helper::Increment(i8::try_from(w.imm16()).map_err(|_| Stop::Unsupported)?), &[h.get(a)])?,
            Bc::AddImm | Bc::AndImm | Bc::OrImm | Bc::XorImm | Bc::ShlImm | Bc::SarImm | Bc::ShrImm => {
                let r = Self::int(h, w.imm16().into());
                self.arith(h, Self::binary_op(op).ok_or(Stop::Unsupported)?, h.get(a), r)?
            }
            Bc::Neg | Bc::FNeg => match self.as_float(h, h.get(a)) {
                Some(f) => {
                    let minus = h.push(Op::Bits((-1.0f64).to_bits()), Rep::F64);
                    Self::binary(h, Binary::Mul, f, minus)
                }
                None => Self::helper(h, Helper::Unary(UnaryOp::Neg), &[h.get(a)])?,
            },
            Bc::Not => match if self.is_generic(h) { None } else { self.as_low_int(h, h.get(a)) } {
                Some(i) => {
                    let ones = Self::int(h, -1);
                    Self::binary(h, Binary::Xor, i, ones)
                }
                None => Self::helper(h, Helper::Unary(UnaryOp::BitNot), &[h.get(a)])?,
            },
            Bc::Seq | Bc::Sne | Bc::LooseEq | Bc::Slt | Bc::Sle | Bc::Sgt | Bc::Sge => {
                let (cmp, negate) = Self::compare_op(op).ok_or(Stop::Unsupported)?;
                let v = self.comparison(h, cmp, h.get(a), h.get(b))?;
                if negate { Self::not(h, v) } else { v }
            }
            Bc::JumpIfEq | Bc::JumpIfNe | Bc::JumpIfLt | Bc::JumpIfLe | Bc::JumpIfGt | Bc::JumpIfGe | Bc::JumpIfNotLt | Bc::JumpIfNotLe | Bc::JumpIfNotGt | Bc::JumpIfNotGe => {
                let (cmp, negate) = Self::compare_op(op).ok_or(Stop::Unsupported)?;
                let flag = self.comparison(h, cmp, h.get(a), h.get(b))?;
                return Ok(branch(flag, !negate));
            }
            Bc::JumpIfEqImm
            | Bc::JumpIfNeImm
            | Bc::JumpIfLtImm
            | Bc::JumpIfLeImm
            | Bc::JumpIfGtImm
            | Bc::JumpIfGeImm
            | Bc::JumpIfNotLtImm
            | Bc::JumpIfNotLeImm
            | Bc::JumpIfNotGtImm
            | Bc::JumpIfNotGeImm => {
                let (cmp, negate) = Self::compare_op(op).ok_or(Stop::Unsupported)?;
                let r = Self::int(h, w.b().cast_signed().into());
                let flag = self.comparison(h, cmp, h.get(a), r)?;
                return Ok(branch(flag, !negate));
            }
            Bc::Jump | Bc::JumpLoop => return Ok(Flow::Jump(to)),
            Bc::JumpLong => return Ok(Flow::Jump(About::at(pc, w.imm32().cast_signed()))),
            Bc::LoopInc => {
                let one = Self::int(h, 1);
                let next = self.arith(h, BinaryOp::Add, h.get(a), one)?;
                // The states of the comparison are of before the instruction
                let more = self.compare(h, CompareOp::Lt, next, h.get(b))?;
                h.set(a, next);
                return Ok(branch(more, true));
            }
            Bc::JumpIfTrue | Bc::JumpIfFalse => {
                let flag = Self::truthy(h, h.get(a));
                return Ok(branch(flag, op == Bc::JumpIfTrue));
            }
            Bc::JumpIfUndefined | Bc::JumpIfNotUndefined => {
                let flag = Self::is_word(h, h.get(a), ValueBits::UNDEFINED);
                return Ok(branch(flag, op == Bc::JumpIfUndefined));
            }
            Bc::JumpIfNull | Bc::JumpIfNotNull => {
                let flag = Self::is_word(h, h.get(a), ValueBits::NULL);
                return Ok(branch(flag, op == Bc::JumpIfNull));
            }
            Bc::JumpIfNullish | Bc::JumpIfNotNullish => {
                let flag = Self::nullish(h, h.get(a));
                return Ok(branch(flag, op == Bc::JumpIfNullish));
            }
            Bc::TestNull => Self::is_word(h, h.get(a), ValueBits::NULL),
            Bc::TestUndefined => Self::is_word(h, h.get(a), ValueBits::UNDEFINED),
            Bc::ToBoolean => Self::truthy(h, h.get(a)),
            Bc::LogicalNot => {
                let flag = Self::truthy(h, h.get(a));
                Self::not(h, flag)
            }
            Bc::ToNumber | Bc::ToNumeric => match Self::rep(h, h.get(a)) {
                Rep::I32 | Rep::F64 => h.get(a),
                _ => match self.as_float(h, h.get(a)) {
                    Some(f) => f,
                    None => Self::helper(h, if op == Bc::ToNumeric { Helper::ToNumeric } else { Helper::Unary(UnaryOp::Plus) }, &[h.get(a)])?,
                },
            },
            Bc::TypeOf => Self::helper(h, Helper::Unary(UnaryOp::Typeof), &[h.get(a)])?,
            Bc::InstanceOf => Self::helper(h, Helper::InstanceOf, &[h.get(a), h.get(b)])?,
            Bc::GetKeyed if let Some(v) = Self::element_of(h, h.get(a), h.get(b)) => v,
            Bc::GetKeyed if let Some(v) = self.get_typed(h, h.get(a), h.get(b)) => v,
            Bc::GetKeyed => Self::helper(h, Helper::GetKeyed(self.f.id(), pc, self.element(pc)), &[h.get(a), h.get(b)])?,
            Bc::SetKeyed | Bc::SetKeyedSloppy => {
                if self.set_typed(h, h.get(a), h.get(b), h.get(d)) {
                    return Ok(Flow::Next);
                }
                Self::helper(h, Helper::SetKeyed(self.f.id(), pc, op == Bc::SetKeyed, self.element(pc)), &[h.get(a), h.get(b), h.get(d)])?;
                return Ok(Flow::Next);
            }
            Bc::Return => return self.returned(h, h.get(a)),
            Bc::CheckHole => {
                let v = h.get(d);
                match Self::const_word(h, v) {
                    Some(ValueBits::UNINIT) => return Err(Stop::Unsupported),
                    None if Self::rep(h, v) == Rep::Word && !Self::is_virtual(h, v) => {
                        let fs = h.state();
                        Self::js(h, JsNode::CheckNotHole(v, fs), Rep::None);
                    }
                    _ => {}
                }
                return Ok(Flow::Next);
            }
            Bc::LoadContext => self.load_slot(h, h.get(a), Self::slot(w.b()))?,
            Bc::StoreContext => {
                let (c, i) = (h.get(a), Self::slot(w.b()));
                self.part(h, c, i, true)?;
                h.put_off(c, i, h.get(d));
                if self.u.binds_script() {
                    Self::forget_globals(h);
                }
                return Ok(Flow::Next);
            }
            Bc::ContextUp => Self::context_up(h, h.get(a), w.b()),
            Bc::ContextOf => {
                let p = Self::object(h, h.get(a));
                Self::closure_env(h, p)
            }
            Bc::NewFunctionContext | Bc::NewBlockContext => {
                let function = op == Bc::NewFunctionContext;
                let (shape, slots) = match self.f.scope(b) {
                    _ if function && self.f.extension() => return Err(Stop::Unsupported),
                    Some(s) => (s.shape, Self::number_of(s.slots)?),
                    None if function => (self.f.function_scope().ok_or(Stop::Unsupported)?, 0),
                    None => return Err(Stop::Unsupported),
                };
                Self::quiet(h, Helper::CreateContext(shape, slots), vec![h.get(a)])
            }
            Bc::NewClosure => {
                let c = h.get(a);
                let f = Self::quiet(h, Helper::CreateClosure(self.f.id(), w.b().into()), vec![c]);
                h.learn(Fact::Env(f, c));
                f
            }
            Bc::NewObject => self.object_literal(h, w.imm32() as usize)?,
            Bc::NewObjectEmpty => {
                let proto = self.realm(h, Shared::OBJECT_PROTO);
                h.create(Made::Shape(None), vec![proto])
            }
            Bc::NewArray | Bc::NewRegExp => {
                let what = if op == Bc::NewArray { Helper::ArrayLiteral(self.f.id(), w.imm32()) } else { Helper::RegExpLiteral(self.f.id(), w.b().into(), w.a().into()) };
                let fs = h.state();
                Self::js(h, JsNode::Call(what, vec![], Some(fs)), Rep::Word)
            }
            Bc::NewArrayEmpty => Self::quiet(h, Helper::EmptyArray, vec![]),
            Bc::NewRestParameter if h.level() == 0 => Self::quiet(h, Helper::Rest, vec![]),
            Bc::NewRestParameter if self.rest > ARGS_WORDS => return Err(Stop::Unsupported),
            Bc::NewRestParameter => {
                let values = self.given_rest().map(|r| h.get(r)).collect();
                h.create(Made::Array, values)
            }
            Bc::GetIterator => self.iterator(h, h.get(a))?,
            Bc::Throw | Bc::ReThrow => {
                Self::helper(h, Helper::Throw(op == Bc::ReThrow), &[h.get(a)])?;
                // It never comes here
                let fs = h.state();
                h.push(Op::Deopt(fs), Rep::None);
                return Ok(Flow::End);
            }
            Bc::JumpIfReceiver => {
                let flag = Self::is_object(h, h.get(a));
                return Ok(branch(flag, true));
            }
            Bc::DefineKeyed | Bc::DefineInLiteral | Bc::SetInArrayLiteral | Bc::DefineInLiteralNamed | Bc::DefineKeyedNamed => {
                Self::helper(h, Helper::DefineKeyed(matches!(op, Bc::DefineInLiteralNamed | Bc::DefineKeyedNamed)), &[h.get(a), h.get(b), h.get(d)])?;
                return Ok(Flow::Next);
            }
            Bc::LoadNewTarget => match self.constructed() {
                Some((target, _)) => h.get(target),
                None => Self::undefined(h),
            },
            Bc::LoadGlobal | Bc::LoadGlobalTypeof => {
                if let Some(flow) = self.global_accessor(h, d)? {
                    return Ok(flow);
                }
                self.global(h, w.imm32() as usize, op == Bc::LoadGlobalTypeof)?
            }
            Bc::StoreGlobal | Bc::StoreGlobalSloppy => {
                self.store_global(h, w.imm32() as usize, h.get(d))?;
                return Ok(Flow::Next);
            }
            Bc::GetNamed => {
                if let Some(flow) = self.get_accessor(h, h.get(a), d)? {
                    return Ok(flow);
                }
                self.get_named(h, h.get(a), b)?
            }
            Bc::GetPrivate => self.get_private(h, h.get(a), h.get(b))?,
            Bc::HasPrivate => match self.private(h, h.get(a), h.get(b))? {
                Some(fb) => {
                    if !Self::is_virtual(h, h.get(a)) {
                        let p = Self::object(h, h.get(a));
                        self.check_shape(h, p, fb.shape);
                    }
                    Self::flag(h, true)
                }
                None => Self::helper(h, Helper::HasPrivate(self.f.id(), pc), &[h.get(a), h.get(b)])?,
            },
            Bc::SetPrivate | Bc::DefinePrivate => {
                self.set_private(h, h.get(a), h.get(b), h.get(d), op == Bc::DefinePrivate)?;
                return Ok(Flow::Next);
            }
            Bc::SetNamed | Bc::SetNamedSloppy | Bc::DefineNamed => {
                let store = match op {
                    Bc::SetNamed => Store::Strict,
                    Bc::SetNamedSloppy => Store::Sloppy,
                    _ => Store::Define,
                };
                if let Some(flow) = self.set_accessor(h, h.get(a), h.get(d))? {
                    return Ok(flow);
                }
                self.set_named(h, h.get(a), b, h.get(d), store)?;
                return Ok(Flow::Next);
            }
            Bc::Call => return self.call(h, b, a, d),
            Bc::Construct => return self.construct(h, b, a, d),
            Bc::CallSpread => return self.call_spread(h, b, a, d),
            // What a getter gives is called as it is: to go back for another would run the getter again
            Bc::CallNamed if self.f.property(pc as usize).is_some_and(|fb| fb.called.is_some()) => {
                let callee = Self::helper(h, Helper::GetNamed(self.f.id(), Self::number_of(d)?, pc), &[h.get(b + 1)])?;
                h.set(b, callee);
                return Self::call_helper(h, Helper::Call, b, a, b);
            }
            Bc::CallGlobal if self.f.global(pc as usize).is_some_and(|fb| fb.getter.is_some()) => {
                let callee = Self::helper(h, Helper::LoadGlobal(self.f.id(), pc, false), &[])?;
                h.set(b, callee);
                let undefined = Self::undefined(h);
                h.set(b + 1, undefined);
                return Self::call_helper(h, Helper::Call, b, a, b);
            }
            Bc::CallNamed => {
                let callee = self.get_named(h, h.get(b + 1), d)?;
                let callee = h.real(callee)?;
                h.set(b, callee);
                return self.call(h, b, a, b);
            }
            Bc::CallGlobal => {
                let callee = self.global(h, d, false)?;
                h.set(b, callee);
                let undefined = Self::undefined(h);
                h.set(b + 1, undefined);
                return self.call(h, b, a, b);
            }
            _ => return Err(Stop::Unsupported),
        };
        h.set(d, v);
        Ok(Flow::Next)
    }

    fn returned(&self, h: &mut At<'_, 'e, 'p>, v: V) -> R<Flow<'e, 'p>> {
        if h.level() == 0 {
            h.flush()?;
            let v = h.real(v)?;
            return Ok(Flow::Return(Self::js(h, JsNode::Pass(v), Rep::Word)));
        }
        Ok(Flow::Return(match self.constructed() {
            Some((_, this)) if Self::const_word(h, v) == Some(ValueBits::UNDEFINED) => h.get(this),
            Some(_) if !(Self::is_virtual(h, v) || Self::rep(h, v) == Rep::I64) => return Err(Stop::Unsupported),
            _ => v,
        }))
    }
}

impl<'e, 'p> Source for JsSource<'e, 'p> {
    type Language = Js;
    type Fact = Fact;

    /// That two contexts are two is checked ([`distinct`](Self::distinct)).
    const DISTINCT: bool = true;

    fn func(&self) -> Func {
        Func { id: self.f.id(), argc: self.argc, construct: self.construct, rest: self.rest }
    }

    fn instructions(&self) -> usize {
        self.f.len()
    }

    fn registers(&self) -> usize {
        self.f.registers() + if self.construct { 2 } else { 0 } + self.rest + 1
    }

    fn step(&self, pc: u32) -> Step {
        let mut step = self.about.step(self.f, pc);
        step.reads.extend(self.constructed().into_iter().flat_map(|(target, this)| [target, this]));
        if self.f.insn(pc as usize).op() == Some(Bc::NewRestParameter) {
            step.reads.extend(self.given_rest());
        }
        step
    }

    fn enter(&self, h: &mut At<'_, 'e, 'p>) -> Result<(), String> {
        self.entered.set(true);
        // What an earlier round found is of another graph
        self.u.seen.borrow_mut().bindings.clear();
        let cx = h.push(Op::Param(0), Rep::I64);
        self.u.context.set(cx);
        Self::js(h, JsNode::Link, Rep::None);
        let n = self.f.registers();
        if let Kind::Native(args) = self.u.kind {
            let callee = h.push(Op::Param(1), Rep::Word);
            let callee = Self::js(h, JsNode::Untag(callee), Rep::I64);
            h.set(0, callee);
            for r in 1..n {
                let v = if r <= 1 + args {
                    let raw = if r <= 1 + REGISTER_ARGS {
                        h.push(Op::Param(1 + u32::try_from(r).map_err(|e| e.to_string())?), Rep::Word)
                    } else {
                        h.push(Op::Load(Access::WORD, cx, Shared::ARGS + Self::off(r * 8)), Rep::Word)
                    };
                    Self::js(h, JsNode::Plain(raw), Rep::Word)
                } else {
                    Self::undefined(h)
                };
                h.set(r, v);
            }
            return Ok(());
        }
        // The window has the frame's registers, and the header starts with `new.target` and the constructed `this`
        let (window, header) = (h.push(Op::Param(1), Rep::I64), h.push(Op::Param(2), Rep::I64));
        for r in (0..self.registers()).filter(|&r| h.is_live(r)).collect::<Vec<_>>() {
            let (base, i) = if r < n { (window, r) } else { (header, r - n) };
            let v = h.push(Op::Load(Access { anywhere: true, ..Access::WORD }, base, Self::off(i * 8)), Rep::Word);
            h.set(r, v);
        }
        Ok(())
    }

    fn enter_inlined(&self, h: &mut At<'_, 'e, 'p>, args: &[V]) -> Result<(), String> {
        self.entered.set(true);
        let n = self.f.registers();
        let given = args.len() - if self.construct { 2 } else { 0 };
        let passed = given.min(2 + self.f.params()).min(n);
        for (r, &v) in args[..passed].iter().enumerate() {
            h.set(r, v);
        }
        for r in passed..n {
            let v = Self::undefined(h);
            h.set(r, v);
        }
        (n..).zip(&args[given..]).for_each(|(r, &v)| h.set(r, v));
        self.given_rest().zip(&args[given - self.rest..]).for_each(|(r, &v)| h.set(r, v));
        Ok(())
    }

    fn peels(&self) -> bool {
        self.within.is_some()
    }

    fn inlining(&self) -> Inlining {
        Inlining { depth: 3, size: 80, total: usize::MAX, same: 2 }
    }

    fn price(&self, _: u32) -> u32 {
        1
    }

    fn toll(&self) -> u32 {
        0
    }

    fn poll(&self, h: &mut At<'_, 'e, 'p>) -> Result<(), String> {
        let native = h.level() == 0 && matches!(self.u.kind, Kind::Native(_));
        if self.entered.take() {
            if !native {
                return Ok(());
            }
            h.reserve(1);
            let fs = h.state();
            Self::js(h, JsNode::Enter(fs), Rep::None);
        }
        let fs = h.state();
        let v = h.push(Op::Poll(fs), Rep::None);
        h.note(v, Reason::Poll as u32);
        Ok(())
    }

    fn translate(&self, h: &mut At<'_, 'e, 'p>) -> Result<Flow<'e, 'p>, String> {
        let outside = self.within.is_some_and(|(first, last)| !(first..=last).contains(&h.pc()));
        match if outside { Err(Stop::Unsupported) } else { self.load_ahead(h).and_then(|()| self.insn(h)) } {
            Ok(flow) => Ok(flow),
            Err(Stop::Unsupported) => {
                let fs = h.state();
                h.push(Op::Deopt(fs), Rep::None);
                Ok(Flow::End)
            }
            Err(Stop::Broken(e)) => Err(e),
        }
    }

    fn make(&self, h: &mut At<'_, 'e, 'p>, made: &Made, fields: &[V]) -> Result<V, String> {
        let shape = match made {
            Made::Shape(shape) => shape,
            Made::Array if fields.is_empty() => return Ok(Self::quiet(h, Helper::EmptyArray, vec![])),
            Made::Array => return Ok(Self::quiet(h, Helper::Array, fields.to_vec())),
            Made::Iterator => return Ok(Self::quiet(h, Helper::ArrayIterator, fields.to_vec())),
            Made::Next => return Ok(Self::quiet(h, Helper::ArrayNext, vec![])),
        };
        let (passed, more) = fields.split_at(fields.len().min(ARGS_WORDS));
        let o = Self::quiet(h, Helper::Alloc(*shape), passed.to_vec());
        for (slot, &v) in (passed.len() - 1..).zip(more) {
            let (base, at, _) = Self::cell(h, o, slot);
            Self::js(h, JsNode::StoreCell(base, at, v, PROPERTIES), Rep::None);
        }
        Ok(o)
    }

    fn write(&self, h: &mut At<'_, 'e, 'p>, context: V, slot: i32, v: V) -> Result<(), String> {
        let cell = Self::js(h, JsNode::ContextCell(context, slot.cast_unsigned()), Rep::I64);
        Self::js(h, JsNode::StoreCell(cell, 0, v, VARIABLES), Rep::None);
        Ok(())
    }

    fn join(&self, a: Rep, b: Rep) -> Option<Rep> {
        Some(match (a, b) {
            (a, b) if a == b => a,
            (Rep::I32, Rep::F64) | (Rep::F64, Rep::I32) => Rep::F64,
            _ => Rep::Word,
        })
    }

    fn convert(&self, h: &mut At<'_, 'e, 'p>, v: V, to: Rep) -> Result<V, String> {
        match (Self::rep(h, v), to) {
            (Rep::I32, Rep::F64) => Ok(Self::float(h, v)),
            (_, Rep::Word) => Ok(Self::boxed(h, v)),
            (from, _) => Err(alloc::format!("v{v} of {from:?} is no {to:?}")),
        }
    }
}
