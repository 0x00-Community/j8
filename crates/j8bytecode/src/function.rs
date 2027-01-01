use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::{Op, ScopeType, VariableMode, WasmRefType};

#[derive(Clone, Debug)]
pub enum Constant {
    Number(f64),
    String(Box<str>),
    Utf16(Box<[u16]>),
    BigInt(Box<str>),
    Function(u32),
    Scope(ScopeInfo),
    Object(ObjectBoilerplate),
    Array(ArrayBoilerplate),
    Template(TemplateObject),
    Class(ClassBoilerplate),
    Declarations(Vec<GlobalDeclaration>),
    Offset(u32),
    /// A `jtab` table: one offset from the `jtab` instruction per case, `u32::MAX` for a case that falls through.
    JumpTable(Box<[u32]>),
    /// Raw 64-bit bits: a WebAssembly `i64` / `f64` constant.
    Bits(u64),
    /// A WebAssembly `v128`: a constant, or the lane indices of `i8x16.shuffle`.
    V128(u128),
    /// The memory argument of `mem.ld` / `mem.st` and the lane loads and stores.
    MemArg(WasmMemArg),
    /// What `mem.atomic` does.
    Atomic(WasmAtomic),
    /// `call.ind`: the table and the signature's type index.
    Indirect {
        table: u32,
        ty: u32,
    },
    /// A WebAssembly reference type: of `ref.null`, `ref.test`, `ref.cast`.
    RefType(WasmRefType),
    /// The source and target types of `br.cast` / `br.castfail`.
    Cast {
        from: WasmRefType,
        to: WasmRefType,
    },
    /// A WebAssembly type index: of `struct.new`, `array.new`, ….
    Type(u32),
    AsyncIteratorSymbol,
    Reserved,
}

impl PartialEq for Constant {
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            (Self::Number(a), Self::Number(b)) => a.to_bits() == b.to_bits(),
            (Self::String(a), Self::String(b)) | (Self::BigInt(a), Self::BigInt(b)) => a == b,
            (Self::Utf16(a), Self::Utf16(b)) => a == b,
            (Self::Function(a), Self::Function(b)) | (Self::Offset(a), Self::Offset(b)) => a == b,
            _ => false,
        }
    }
}

/// A WebAssembly memory access: which access (`I32Load`, `S128Load8Lane`, …), the memory, the static offset and,
/// for the lane accesses, the lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmMemArg {
    pub op: Op,
    pub memory: u32,
    pub offset: u64,
    pub lane: u8,
}

/// An operator of the WebAssembly threads proposal: what it does to how many bytes, the memory and the static offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WasmAtomic {
    pub op: WasmAtomicOp,
    pub size: u8,
    pub memory: u32,
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmAtomicOp {
    Notify,
    Wait,
    Fence,
    Load,
    Store,
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
    CompareExchange,
}

impl WasmAtomicOp {
    /// What the operator `code` of the prefix `0xfe` does, and to how many bytes.
    pub fn from_wasm(code: u32) -> Option<(Self, u8)> {
        /// From the first load on there are seven of a kind: of an `i32`, an `i64`, and the narrower ones of both.
        const KINDS: [WasmAtomicOp; 9] = [
            WasmAtomicOp::Load,
            WasmAtomicOp::Store,
            WasmAtomicOp::Add,
            WasmAtomicOp::Sub,
            WasmAtomicOp::And,
            WasmAtomicOp::Or,
            WasmAtomicOp::Xor,
            WasmAtomicOp::Exchange,
            WasmAtomicOp::CompareExchange,
        ];
        const SIZES: [u8; 7] = [4, 8, 1, 2, 1, 2, 4];
        match code {
            0 => Some((Self::Notify, 4)),
            1 => Some((Self::Wait, 4)),
            2 => Some((Self::Wait, 8)),
            3 => Some((Self::Fence, 0)),
            _ => {
                let i = code.checked_sub(0x10)? as usize;
                Some((*KINDS.get(i / SIZES.len())?, SIZES[i % SIZES.len()]))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalDeclaration {
    pub name: Box<str>,
    pub function: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ScopeInfo {
    pub scope_type: Option<ScopeType>,
    pub variables: Vec<ContextVariable>,
    pub has_extension: bool,
}

#[derive(Clone, Debug)]
pub struct ContextVariable {
    pub name: Box<str>,
    pub mode: VariableMode,
    pub role: VariableRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum EvalDeclaration {
    Var = 1,
    Function = 2,
    /// The `var` that a function of a block is as well (Annex B.3.3), unless the name is taken
    Hoisted = 3,
    /// As that, of a script
    HoistedGlobal = 4,
}

impl TryFrom<i32> for EvalDeclaration {
    type Error = i32;

    fn try_from(v: i32) -> Result<Self, i32> {
        match v {
            1 => Ok(EvalDeclaration::Var),
            2 => Ok(EvalDeclaration::Function),
            3 => Ok(EvalDeclaration::Hoisted),
            4 => Ok(EvalDeclaration::HoistedGlobal),
            v => Err(v),
        }
    }
}

impl From<EvalDeclaration> for i32 {
    fn from(d: EvalDeclaration) -> i32 {
        d as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariableRole {
    Local,
    Parameter(u16),
    FunctionName,
}

pub struct Context;

impl Context {
    pub const MIN_SLOTS: u32 = 2;
}

#[derive(Clone, Debug)]
pub struct ObjectBoilerplate {
    pub properties: Vec<(Box<str>, Option<LiteralValue>)>,
}

#[derive(Clone, Debug)]
pub struct ArrayBoilerplate {
    pub elements: Vec<Option<LiteralValue>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LiteralValue {
    Number(f64),
    String(Box<str>),
    Bool(bool),
    Null,
    Undefined,
    Hole,
}

#[derive(Clone, Debug)]
pub struct TemplateObject {
    pub cooked: Vec<Option<Box<str>>>,
    pub raw: Vec<Box<str>>,
}

#[derive(Clone, Debug, Default)]
pub struct ClassBoilerplate {
    pub members: Vec<ClassMember>,
}

#[derive(Clone, Debug)]
pub struct ClassMember {
    pub name: Option<Box<str>>,
    pub kind: MemberKind,
    pub statik: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberKind {
    Method,
    Getter,
    Setter,
    Field,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandlerEntry {
    pub start: u32,
    pub end: u32,
    pub handler: u32,
    pub context: i32,
    pub prediction: CatchPrediction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchPrediction {
    Uncaught,
    Caught,
    Promise,
    AsyncAwait,
    UncaughtAsyncAwait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourcePosition {
    pub offset: u32,
    pub source: u32,
}

impl SourcePosition {
    /// Set in `source` where a pattern takes a value apart: null and undefined have a message of their own there.
    pub const PATTERN: u32 = 1 << 31;

    pub fn place(self) -> u32 {
        self.source & !Self::PATTERN
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalVariable {
    pub name: Box<str>,
    pub register: i32,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugTable {
    pub statements: Vec<SourcePosition>,
    pub locals: Vec<LocalVariable>,
}

pub struct ContinuationToken;

impl ContinuationToken {
    pub const FALLTHROUGH: i32 = -1;
    pub const RETHROW: i32 = 0;
}
