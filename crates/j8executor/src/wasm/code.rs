use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64};

use j8bytecode::{Decoded, Decoder, OperandValue, WasmBytecode, WasmBytecode as B, WasmFunction, WasmHandler, WasmModule, WasmOperandType, WasmReferences};
use j8lockfree::OnceBox;

use super::WasmMachine;

/// What the interpreter's loop runs. Most are one bytecode; those with `Word` have a constant for their last operand, which the bytecode before loads,
/// and those with `If` are a comparison with the jump after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Op {
    /// What no function has; running on past the last instruction ends here too
    Invalid,
    /// The end of an instruction that runs on its own: see [`Code::stepping`]
    Stop,
    /// `rare[a]`: [`WasmStore::rare`](super::WasmStore) runs it, with the frame as it is
    Rare,
    /// `rare[a]`, which [`super::simd`] runs
    Vector,
    /// `rare[a]`, which [`super::gc`] runs
    Object,
    Jump,
    JumpIfZero,
    JumpIfNonZero,
    BrTable,
    Return,
    Call,
    CallIndirect,
    Mov,
    /// Two: `a = b`, then `d = c`
    Movs,
    /// Of a register that may hold a vector
    MovWide,
    Select,
    /// Writes `c` as it is
    Word,
    /// As [`Op::Word`], widened with its sign
    Signed,
    Constant,
    /// Only of a number, as [`Op::GlobalSet`]
    GlobalGet,
    GlobalSet,
    I32LoadMem,
    I32LoadMem8S,
    I32LoadMem8U,
    I32LoadMem16S,
    I32LoadMem16U,
    I64LoadMem,
    I64LoadMem8S,
    I64LoadMem16S,
    I64LoadMem32S,
    StoreMem8,
    StoreMem16,
    StoreMem32,
    StoreMem64,
    RefIsNull,
    RefAsNonNull,
    RefEq,
    I32Add,
    I32Sub,
    I32Mul,
    I32DivS,
    I32DivU,
    I32RemU,
    I32RemS,
    I32And,
    I32Ior,
    I32Xor,
    I32Shl,
    I32ShrS,
    I32ShrU,
    I32Rol,
    I32Ror,
    I32Clz,
    I32Ctz,
    I32Popcnt,
    I32Eqz,
    I32Eq,
    I32Ne,
    I32LtS,
    I32LtU,
    I32GtS,
    I32GtU,
    I32LeS,
    I32LeU,
    I32GeS,
    I32GeU,
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64DivU,
    I64RemU,
    I64RemS,
    I64And,
    I64Ior,
    I64Xor,
    I64Shl,
    I64ShrS,
    I64ShrU,
    I64Rol,
    I64Ror,
    I64Clz,
    I64Ctz,
    I64Popcnt,
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64LtU,
    I64GtS,
    I64GtU,
    I64LeS,
    I64LeU,
    I64GeS,
    I64GeU,
    F32Eq,
    F32Ne,
    F32Lt,
    F32Gt,
    F32Le,
    F32Ge,
    F64Eq,
    F64Ne,
    F64Lt,
    F64Gt,
    F64Le,
    F64Ge,
    F32Abs,
    F32Neg,
    F32Ceil,
    F32Floor,
    F32Trunc,
    F32NearestInt,
    F32Sqrt,
    F32Add,
    F32Sub,
    F32Mul,
    F32Div,
    F32Min,
    F32Max,
    F32CopySign,
    F64Abs,
    F64Neg,
    F64Ceil,
    F64Floor,
    F64Trunc,
    F64NearestInt,
    F64Sqrt,
    F64Add,
    F64Sub,
    F64Mul,
    F64Div,
    F64Min,
    F64Max,
    F64CopySign,
    I32ConvertI64,
    I32SConvertF32,
    I32UConvertF32,
    I32SConvertF64,
    I32UConvertF64,
    I64SConvertF32,
    I64UConvertF32,
    I64SConvertF64,
    I64UConvertF64,
    I32SConvertSatF32,
    I32UConvertSatF32,
    I32SConvertSatF64,
    I32UConvertSatF64,
    I64SConvertSatF32,
    I64UConvertSatF32,
    I64SConvertSatF64,
    I64UConvertSatF64,
    I64SConvertI32,
    I64UConvertI32,
    F32SConvertI32,
    F32UConvertI32,
    F32SConvertI64,
    F32UConvertI64,
    F32ConvertF64,
    F64SConvertI32,
    F64UConvertI32,
    F64SConvertI64,
    F64UConvertI64,
    F64ConvertF32,
    I32ReinterpretF32,
    F32ReinterpretI32,
    I64ReinterpretF64,
    F64ReinterpretI64,
    I32SExtendI8,
    I32SExtendI16,
    I64SExtendI8,
    I64SExtendI16,
    I64SExtendI32,
    I32AddWord,
    I32AndWord,
    I32IorWord,
    I32XorWord,
    I32ShlWord,
    I32ShrSWord,
    I32ShrUWord,
    I32MulWord,
    I32RolWord,
    I32RorWord,
    I64AddWord,
    I64AndWord,
    I64IorWord,
    I64XorWord,
    I64ShlWord,
    I64ShrSWord,
    I64ShrUWord,
    I64MulWord,
    I64RolWord,
    I64RorWord,
    /// `a = b + (c << d)`, of 32 bits
    AddShifted,
    /// `a += b`, and goes to `c` if that is not 0
    AddWordIf,
    /// `a = load(load(b + d) + c)`, of 32 bits
    LoadThrough,
    /// Stores `b` of 32 bits at `a + c`
    StoreWord,
    IfI32Eq,
    IfI32EqWord,
    IfI32Ne,
    IfI32NeWord,
    IfI32LtS,
    IfI32LtSWord,
    IfI32LtU,
    IfI32LtUWord,
    IfI32GtS,
    IfI32GtSWord,
    IfI32GtU,
    IfI32GtUWord,
    IfI32LeS,
    IfI32LeSWord,
    IfI32LeU,
    IfI32LeUWord,
    IfI32GeS,
    IfI32GeSWord,
    IfI32GeU,
    IfI32GeUWord,
    IfI64Eq,
    IfI64EqWord,
    IfI64Ne,
    IfI64NeWord,
    IfI64LtS,
    IfI64LtSWord,
    IfI64LtU,
    IfI64LtUWord,
    IfI64GtS,
    IfI64GtSWord,
    IfI64GtU,
    IfI64GtUWord,
    IfI64LeS,
    IfI64LeSWord,
    IfI64LeU,
    IfI64LeUWord,
    IfI64GeS,
    IfI64GeSWord,
    IfI64GeU,
    IfI64GeUWord,
    /// Goes to `c` if `a & b` is not 0
    IfI32AndWord,
    IfNotI32AndWord,
}

impl Op {
    /// The operator of a bytecode that makes one number of one or two.
    fn scalar(b: WasmBytecode) -> Option<Self> {
        macro_rules! same {
            ($($name:ident)*) => {
                match b {
                    $(B::$name => Some(Self::$name),)*
                    _ => None,
                }
            };
        }
        same!(RefIsNull RefAsNonNull RefEq I32Add I32Sub I32Mul I32DivS I32DivU I32RemU I32RemS I32And I32Ior I32Xor I32Shl I32ShrS I32ShrU I32Rol I32Ror I32Clz I32Ctz I32Popcnt I32Eqz I32Eq I32Ne I32LtS I32LtU I32GtS I32GtU I32LeS I32LeU I32GeS I32GeU I64Add I64Sub I64Mul I64DivS I64DivU I64RemU I64RemS I64And I64Ior I64Xor I64Shl I64ShrS I64ShrU I64Rol I64Ror I64Clz I64Ctz I64Popcnt I64Eqz I64Eq I64Ne I64LtS I64LtU I64GtS I64GtU I64LeS I64LeU I64GeS I64GeU F32Eq F32Ne F32Lt F32Gt F32Le F32Ge F64Eq F64Ne F64Lt F64Gt F64Le F64Ge F32Abs F32Neg F32Ceil F32Floor F32Trunc F32NearestInt F32Sqrt F32Add F32Sub F32Mul F32Div F32Min F32Max F32CopySign F64Abs F64Neg F64Ceil F64Floor F64Trunc F64NearestInt F64Sqrt F64Add F64Sub F64Mul F64Div F64Min F64Max F64CopySign I32ConvertI64 I32SConvertF32 I32UConvertF32 I32SConvertF64 I32UConvertF64 I64SConvertF32 I64UConvertF32 I64SConvertF64 I64UConvertF64 I32SConvertSatF32 I32UConvertSatF32 I32SConvertSatF64 I32UConvertSatF64 I64SConvertSatF32 I64UConvertSatF32 I64SConvertSatF64 I64UConvertSatF64 I64SConvertI32 I64UConvertI32 F32SConvertI32 F32UConvertI32 F32SConvertI64 F32UConvertI64 F32ConvertF64 F64SConvertI32 F64UConvertI32 F64SConvertI64 F64UConvertI64 F64ConvertF32 I32ReinterpretF32 F32ReinterpretI32 I64ReinterpretF64 F64ReinterpretI64 I32SExtendI8 I32SExtendI16 I64SExtendI8 I64SExtendI16 I64SExtendI32)
    }

    /// An operator whose second operand is a constant
    fn word(b: WasmBytecode) -> Option<Self> {
        Some(match b {
            B::I32Add | B::I32Sub => Self::I32AddWord,
            B::I32Mul => Self::I32MulWord,
            B::I32Rol => Self::I32RolWord,
            B::I32Ror => Self::I32RorWord,
            B::I32And => Self::I32AndWord,
            B::I32Ior => Self::I32IorWord,
            B::I32Xor => Self::I32XorWord,
            B::I32Shl => Self::I32ShlWord,
            B::I32ShrS => Self::I32ShrSWord,
            B::I32ShrU => Self::I32ShrUWord,
            B::I64Mul => Self::I64MulWord,
            B::I64Rol => Self::I64RolWord,
            B::I64Ror => Self::I64RorWord,
            B::I64And => Self::I64AndWord,
            B::I64Ior => Self::I64IorWord,
            B::I64Xor => Self::I64XorWord,
            B::I64Shl => Self::I64ShlWord,
            B::I64ShrS => Self::I64ShrSWord,
            B::I64ShrU => Self::I64ShrUWord,
            B::I64Add | B::I64Sub => Self::I64AddWord,
            _ => return None,
        })
    }

    /// The jump that is taken when the comparison `b` gives `wanted`, and the one that compares with a constant.
    fn compare(b: WasmBytecode, wanted: bool) -> Option<(Self, Self)> {
        Some(match (b, wanted) {
            (B::I32Eq, true) | (B::I32Ne, false) => (Self::IfI32Eq, Self::IfI32EqWord),
            (B::I32Ne, true) | (B::I32Eq, false) => (Self::IfI32Ne, Self::IfI32NeWord),
            (B::I32LtS, true) | (B::I32GeS, false) => (Self::IfI32LtS, Self::IfI32LtSWord),
            (B::I32LtU, true) | (B::I32GeU, false) => (Self::IfI32LtU, Self::IfI32LtUWord),
            (B::I32GtS, true) | (B::I32LeS, false) => (Self::IfI32GtS, Self::IfI32GtSWord),
            (B::I32GtU, true) | (B::I32LeU, false) => (Self::IfI32GtU, Self::IfI32GtUWord),
            (B::I32LeS, true) | (B::I32GtS, false) => (Self::IfI32LeS, Self::IfI32LeSWord),
            (B::I32LeU, true) | (B::I32GtU, false) => (Self::IfI32LeU, Self::IfI32LeUWord),
            (B::I32GeS, true) | (B::I32LtS, false) => (Self::IfI32GeS, Self::IfI32GeSWord),
            (B::I32GeU, true) | (B::I32LtU, false) => (Self::IfI32GeU, Self::IfI32GeUWord),
            (B::I64Eq, true) | (B::I64Ne, false) => (Self::IfI64Eq, Self::IfI64EqWord),
            (B::I64Ne, true) | (B::I64Eq, false) => (Self::IfI64Ne, Self::IfI64NeWord),
            (B::I64LtS, true) | (B::I64GeS, false) => (Self::IfI64LtS, Self::IfI64LtSWord),
            (B::I64LtU, true) | (B::I64GeU, false) => (Self::IfI64LtU, Self::IfI64LtUWord),
            (B::I64GtS, true) | (B::I64LeS, false) => (Self::IfI64GtS, Self::IfI64GtSWord),
            (B::I64GtU, true) | (B::I64LeU, false) => (Self::IfI64GtU, Self::IfI64GtUWord),
            (B::I64LeS, true) | (B::I64GtS, false) => (Self::IfI64LeS, Self::IfI64LeSWord),
            (B::I64LeU, true) | (B::I64GtU, false) => (Self::IfI64LeU, Self::IfI64LeUWord),
            (B::I64GeS, true) | (B::I64LtS, false) => (Self::IfI64GeS, Self::IfI64GeSWord),
            (B::I64GeU, true) | (B::I64LtU, false) => (Self::IfI64GeU, Self::IfI64GeUWord),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Inst {
    pub op: Op,
    pub d: u16,
    pub a: u32,
    pub b: u32,
    pub c: u32,
}

impl Inst {
    const INVALID: Self = Self { op: Op::Invalid, d: 0, a: 0, b: 0, c: 0 };
}

#[derive(Clone, Copy)]
enum Source {
    Function(usize),
    Init(usize),
}

/// A function as the interpreter runs it: an instruction for each bytecode, so that a place in one is the same place in the other. An instruction that
/// does the work of those after it too goes on past them; they stay, for the jumps that lead to them.
///
/// Every register an instruction names is one of `registers`, and every place it goes to is one of `insts`, whose last is [`Op::Invalid`].
pub struct Code {
    pub insts: Box<[Inst]>,
    /// The bytecodes the loop does not run itself. Where they jump to is a place, not a distance.
    pub rare: Box<[Decoded<WasmBytecode>]>,
    pub bits: Box<[u64]>,
    pub tables: Box<[Box<[u32]>]>,
    /// With places
    pub handlers: Box<[WasmHandler]>,
    /// With places
    pub references: WasmReferences,
    pub params: u32,
    pub results: u32,
    pub locals: u32,
    pub registers: u32,
    pub vector: bool,
    pub memory64: Option<bool>,
    /// Whether a memory of the module may be changed by other agents
    pub shared: bool,
    pub jit: OnceBox<WasmMachine>,
    pub calls: AtomicU32,
    pub loops: AtomicU32,
    pub imports: u32,
    pub entries: usize,
    entry: usize,
    module: Arc<WasmModule>,
    source: Source,
    stepping: OnceBox<Self>,
}

/// What [`Code::new`] needs to know of the module
#[derive(Clone, Copy)]
pub struct Surroundings<'a> {
    pub module: &'a Arc<WasmModule>,
    pub memory64: Option<bool>,
    pub shared: bool,
    pub imports: u32,
    pub entries: &'a [AtomicU64],
}

impl Code {
    pub fn function(around: Surroundings<'_>, index: usize) -> Self {
        let entry = around.entries.get(index).map_or(0, |c| core::ptr::from_ref(c) as usize);
        Self { entries: around.entries.as_ptr() as usize, entry, shared: around.shared, ..Self::new(around.module.clone(), Source::Function(index), around.memory64, around.imports, false) }
    }

    pub fn init(around: Surroundings<'_>, index: usize) -> Self {
        Self::new(around.module.clone(), Source::Init(index), around.memory64, around.imports, false)
    }

    /// The same function where every instruction does the work of one bytecode and a [`Op::Stop`] follows it: the instruction at `i` is at `2 * i`.
    pub fn stepping(&self) -> &Self {
        self.stepping.get_or_init(|| Self::new(self.module.clone(), self.source, self.memory64, self.imports, true))
    }

    pub fn entry(&self) -> Option<&AtomicU64> {
        (self.entry != 0).then(|| unsafe { &*(self.entry as *const AtomicU64) })
    }

    fn of(module: &WasmModule, source: Source) -> &WasmFunction {
        match source {
            Source::Function(i) => &module.functions[i],
            Source::Init(i) => &module.inits[i],
        }
    }

    pub fn bytecode(&self) -> &WasmFunction {
        Self::of(&self.module, self.source)
    }

    /// The bytecodes, and for each byte of the code the place of the one that starts there.
    pub fn decode(f: &WasmFunction) -> (Vec<Decoded<WasmBytecode>>, Vec<u32>) {
        let ops: Vec<Decoded<WasmBytecode>> = Decoder::<WasmBytecode>::from(&f.code[..]).map_while(Result::ok).collect();
        let mut at = alloc::vec![u32::MAX; f.code.len() + 1];
        for (i, d) in ops.iter().enumerate() {
            at[d.offset] = u32::try_from(i).unwrap_or(u32::MAX);
        }
        at[f.code.len()] = u32::try_from(ops.len()).unwrap_or(u32::MAX);
        (ops, at)
    }

    fn new(module: Arc<WasmModule>, source: Source, memory64: Option<bool>, imports: u32, stepping: bool) -> Self {
        let f = Self::of(&module, source);
        let (ops, at) = Self::decode(f);
        let mut b = Builder { f, module: &module, ops: &ops, at: &at, near: memory64 == Some(false), step: 1 + u32::from(stepping), rare: Vec::new() };
        let mut insts = Vec::with_capacity(ops.len() * b.step as usize + 1);
        for (i, d) in ops.iter().enumerate() {
            let fused = if stepping { None } else { b.fused(i) };
            insts.push(fused.or_else(|| b.single(d)).unwrap_or(Inst::INVALID));
            if stepping {
                insts.push(Inst { op: Op::Stop, ..Inst::INVALID });
            }
        }
        insts.push(Inst::INVALID);
        let handlers = f.handlers.iter().map(|h| {
            let catches = h.catches.iter().map(|c| j8bytecode::WasmCatch { target: b.place(c.target), ..*c }).collect();
            WasmHandler { start: b.place(h.start), end: b.place(h.end), depth: h.depth, catches, delegate: h.delegate }
        });
        let (handlers, tables) = (handlers.collect(), f.tables.iter().map(|t| t.iter().map(|&byte| b.landing(byte)).collect()).collect());
        let (references, rare) = (b.references(), b.rare.into());
        Self {
            insts: insts.into(),
            rare,
            bits: f.bits.clone(),
            tables,
            handlers,
            references,
            params: f.params,
            results: f.results,
            locals: f.locals,
            registers: f.registers,
            vector: f.vector,
            memory64,
            shared: false,
            jit: OnceBox::default(),
            calls: AtomicU32::new(0),
            loops: AtomicU32::new(0),
            imports,
            entries: 0,
            entry: 0,
            source,
            stepping: OnceBox::default(),
            module,
        }
    }
}

/// How many jumps are followed to where they lead
const MOST_JUMPS: usize = 8;

struct Builder<'a> {
    f: &'a WasmFunction,
    module: &'a WasmModule,
    ops: &'a [Decoded<WasmBytecode>],
    at: &'a [u32],
    /// Whether memory 0 has addresses of 32 bits
    near: bool,
    /// How many instructions there are for a bytecode
    step: u32,
    rare: Vec<Decoded<WasmBytecode>>,
}

impl Builder<'_> {
    /// Where a jump to `byte` ends, past the jumps that only lead on from there.
    fn landing(&self, byte: u32) -> u32 {
        let mut byte = byte;
        for _ in 0..MOST_JUMPS {
            let next = self.at.get(byte as usize).and_then(|&i| self.ops.get(i as usize)).filter(|d| d.bytecode == B::Jump);
            let Some(to) = next.and_then(|d| Self::distant(d, d.operands[0])) else { break };
            byte = to;
        }
        self.place(byte)
    }

    fn distant(d: &Decoded<WasmBytecode>, distance: OperandValue) -> Option<u32> {
        OperandValue::try_from(d.offset).ok().and_then(|at| u32::try_from(at + distance).ok())
    }

    /// The place of the bytecode at `byte`; past all there are if none starts there.
    fn place(&self, byte: u32) -> u32 {
        let none = u32::try_from(self.ops.len()).unwrap_or(u32::MAX);
        self.at.get(byte as usize).map_or(none, |&i| i.min(none)) * self.step
    }

    fn target(&self, d: &Decoded<WasmBytecode>, distance: OperandValue) -> u32 {
        self.landing(Self::distant(d, distance).unwrap_or(u32::MAX))
    }

    fn register(&self, o: OperandValue) -> Option<u32> {
        u32::try_from(o).ok().filter(|&r| r < self.f.registers)
    }

    /// Registers that hold something but between two bytecodes: an operand that the next takes off the stack.
    fn passing(&self, o: OperandValue) -> bool {
        o >= OperandValue::from(self.f.locals)
    }

    fn references(&self) -> WasmReferences {
        let mut calls = self.f.references.calls.to_vec();
        let mut i = 0;
        while let Some(&n) = calls.get(i + 1) {
            calls[i] = self.place(calls[i]);
            i += 2 + n as usize;
        }
        WasmReferences { always: self.f.references.always.clone(), calls: calls.into() }
    }

    /// A number, neither a reference nor a vector
    fn plain_global(&self, index: OperandValue) -> bool {
        let Ok(index) = usize::try_from(index) else { return false };
        let imported = self.module.imports.iter().filter_map(|i| if let j8bytecode::WasmImportKind::Global(g) = i.kind { Some(g) } else { None });
        let ty = imported.chain(self.module.globals.iter().map(|g| g.ty)).nth(index);
        ty.is_some_and(|g| !matches!(g.content, j8bytecode::WasmValType::Ref(_) | j8bytecode::WasmValType::V128))
    }

    fn rare(&mut self, op: Op, d: &Decoded<WasmBytecode>) -> Option<Inst> {
        let mut d = d.clone();
        let types = d.bytecode.operand_types();
        for (i, t) in types.iter().enumerate() {
            match t {
                WasmOperandType::Reg => {
                    self.register(d.operands[i])?;
                }
                WasmOperandType::Offset => d.operands[i] = OperandValue::from(self.target(&d, d.operands[i])),
                _ => {}
            }
        }
        self.rare.push(d);
        Some(Inst { op, a: u32::try_from(self.rare.len() - 1).ok()?, ..Inst::INVALID })
    }

    fn single(&mut self, d: &Decoded<WasmBytecode>) -> Option<Inst> {
        let o = d.operands.all();
        let inst = |op: Op, a: u32, b: u32, c: u32| Some(Inst { op, d: 0, a, b, c });
        if let Some(op) = Op::scalar(d.bytecode) {
            let c = if d.operands.len() > 2 { self.register(o[2])? } else { 0 };
            return inst(op, self.register(o[0])?, self.register(o[1])?, c);
        }
        let reach = (self.near && o[2] == 0).then(|| u32::try_from(o[3]).ok()).flatten();
        match d.bytecode {
            B::Jump => inst(Op::Jump, 0, 0, self.target(d, o[0])),
            B::JumpIfZero => inst(Op::JumpIfZero, self.register(o[0])?, 0, self.target(d, o[1])),
            B::JumpIfNonZero => inst(Op::JumpIfNonZero, self.register(o[0])?, 0, self.target(d, o[1])),
            B::BrTable => {
                let table = u32::try_from(o[1]).ok()?;
                self.f.tables.get(table as usize).filter(|t| !t.is_empty())?;
                inst(Op::BrTable, self.register(o[0])?, 0, table)
            }
            B::Return => {
                let (first, n) = (self.register(o[0])?, u32::try_from(o[1]).ok()?);
                first.checked_add(n).filter(|&end| end <= self.f.registers)?;
                inst(Op::Return, first, n, 0)
            }
            B::CallFunction => inst(Op::Call, u32::try_from(o[0]).ok()?, self.register(o[1])?, 0),
            B::CallIndirect => self.rare(Op::CallIndirect, d),
            B::Mov => inst(if self.f.vector { Op::MovWide } else { Op::Mov }, self.register(o[0])?, self.register(o[1])?, 0),
            B::Select if !self.f.vector => match u16::try_from(self.register(o[3])?) {
                Ok(condition) => Some(Inst { op: Op::Select, d: condition, a: self.register(o[0])?, b: self.register(o[1])?, c: self.register(o[2])? }),
                Err(_) => self.rare(Op::Rare, d),
            },
            B::I32Const | B::F32Const => inst(Op::Word, self.register(o[0])?, 0, u32::from_ne_bytes(i32::try_from(o[1]).ok()?.to_ne_bytes())),
            B::I64Const => match i32::try_from(o[1]) {
                Ok(v) => inst(Op::Signed, self.register(o[0])?, 0, u32::from_ne_bytes(v.to_ne_bytes())),
                Err(_) => self.rare(Op::Rare, d),
            },
            B::I64ConstPool | B::F64Const => {
                let c = u32::try_from(o[1]).ok()?;
                self.f.bits.get(c as usize)?;
                inst(Op::Constant, self.register(o[0])?, 0, c)
            }
            B::RefNull => inst(Op::Word, self.register(o[0])?, 0, 0),
            B::GlobalGet if self.plain_global(o[1]) => inst(Op::GlobalGet, self.register(o[0])?, 0, u32::try_from(o[1]).ok()?),
            B::GlobalSet if self.plain_global(o[0]) => inst(Op::GlobalSet, self.register(o[1])?, 0, u32::try_from(o[0]).ok()?),
            b => match (Self::access(b), reach) {
                (Some(op), Some(offset)) => inst(op, self.register(o[0])?, self.register(o[1])?, offset),
                _ => self.rare(
                    if Self::vector(b) {
                        Op::Vector
                    } else if Self::object(b) {
                        Op::Object
                    } else {
                        Op::Rare
                    },
                    d,
                ),
            },
        }
    }

    fn access(b: WasmBytecode) -> Option<Op> {
        Some(match b {
            B::I32LoadMem | B::F32LoadMem | B::I64LoadMem32U => Op::I32LoadMem,
            B::I32LoadMem8S => Op::I32LoadMem8S,
            B::I32LoadMem8U | B::I64LoadMem8U => Op::I32LoadMem8U,
            B::I32LoadMem16S => Op::I32LoadMem16S,
            B::I32LoadMem16U | B::I64LoadMem16U => Op::I32LoadMem16U,
            B::I64LoadMem | B::F64LoadMem => Op::I64LoadMem,
            B::I64LoadMem8S => Op::I64LoadMem8S,
            B::I64LoadMem16S => Op::I64LoadMem16S,
            B::I64LoadMem32S => Op::I64LoadMem32S,
            B::I32StoreMem8 | B::I64StoreMem8 => Op::StoreMem8,
            B::I32StoreMem16 | B::I64StoreMem16 => Op::StoreMem16,
            B::I32StoreMem | B::F32StoreMem | B::I64StoreMem32 => Op::StoreMem32,
            B::I64StoreMem | B::F64StoreMem => Op::StoreMem64,
            _ => return None,
        })
    }

    const fn vector(b: WasmBytecode) -> bool {
        b.page_prefix().is_none() && (b as u16) >> u8::BITS == 1
    }

    const fn object(b: WasmBytecode) -> bool {
        matches!(
            b,
            B::StructNew
                | B::StructNewDefault
                | B::StructGet
                | B::StructGetS
                | B::StructGetU
                | B::StructSet
                | B::ArrayNew
                | B::ArrayNewDefault
                | B::ArrayNewFixed
                | B::ArrayNewData
                | B::ArrayNewElem
                | B::ArrayGet
                | B::ArrayGetS
                | B::ArrayGetU
                | B::ArraySet
                | B::ArrayLen
                | B::ArrayFill
                | B::ArrayCopy
                | B::ArrayInitData
                | B::ArrayInitElem
                | B::RefTest
                | B::RefTestNull
                | B::RefCast
                | B::RefCastNull
                | B::AnyConvertExtern
                | B::ExternConvertAny
                | B::RefI31
                | B::I31GetS
                | B::I31GetU
        )
    }

    /// The instruction for the bytecode at `i` with some of those after it
    fn fused(&self, i: usize) -> Option<Inst> {
        let d = &self.ops[i];
        match d.bytecode {
            B::I32Const | B::I64Const => self.with_constant(i),
            B::Mov => self.with_move(i),
            B::I32LoadMem => self.with_load(i),
            b => {
                let (wanted, target, more) = self.jump_of(i + 1, d.operands.first().copied()?)?;
                let o = d.operands.all();
                let (op, b) = match b {
                    B::I32Eqz => (Op::compare(B::I32Eq, wanted)?.1, 0),
                    B::I64Eqz => (Op::compare(B::I64Eq, wanted)?.1, 0),
                    _ => (Op::compare(b, wanted)?.0, self.register(o[2])?),
                };
                Some(Inst { op, d: more, a: self.register(o[1])?, b, c: target })
            }
        }
    }

    /// The jump at `i` if it asks for `condition`, which nothing asks for again: whether it is taken when that is not 0, and where to
    fn jump(&self, i: usize, condition: OperandValue) -> Option<(bool, u32)> {
        let d = self.ops.get(i)?;
        let wanted = match d.bytecode {
            B::JumpIfZero => false,
            B::JumpIfNonZero => true,
            _ => return None,
        };
        (d.operands[0] == condition && self.passing(condition)).then(|| (wanted, self.target(d, d.operands[1])))
    }

    /// As [`Self::jump`], past an `i32.eqz`, with how many bytecodes that are.
    fn jump_of(&self, i: usize, condition: OperandValue) -> Option<(bool, u32, u16)> {
        let d = self.ops.get(i)?;
        if d.bytecode == B::I32Eqz && d.operands[1] == condition && self.passing(condition) {
            return self.jump(i + 1, d.operands[0]).map(|(wanted, target)| (!wanted, target, 2));
        }
        self.jump(i, condition).map(|(wanted, target)| (wanted, target, 1))
    }

    fn with_move(&self, i: usize) -> Option<Inst> {
        let (to, from) = (self.ops[i].operands[0], self.register(self.ops[i].operands[1])?);
        if let Some((wanted, target)) = self.jump(i + 1, to) {
            return Some(Inst { op: if wanted { Op::JumpIfNonZero } else { Op::JumpIfZero }, d: 1, a: from, b: 0, c: target });
        }
        let next = self.ops.get(i + 1)?;
        let o = next.operands.all();
        match next.bytecode {
            B::Return if o[0] == to && o[1] == 1 => Some(Inst { op: Op::Return, d: 0, a: from, b: 1, c: 0 }),
            B::Mov if !self.f.vector => Some(Inst { op: Op::Movs, d: u16::try_from(self.register(o[0])?).ok()?, a: self.register(to)?, b: from, c: self.register(o[1])? }),
            _ => None,
        }
    }

    /// A load of 32 bits from memory 0 where the next bytecode takes what it gives
    fn with_load(&self, i: usize) -> Option<Inst> {
        let (o, next) = (self.ops[i].operands.all(), self.ops.get(i + 1)?);
        let n = next.operands.all();
        if !self.near || o[2] != 0 || !self.passing(o[0]) || n[1] != o[0] {
            return None;
        }
        let (b, d) = (self.register(o[1])?, u16::try_from(o[3]).ok()?);
        match next.bytecode {
            B::I32LoadMem if n[2] == 0 => Some(Inst { op: Op::LoadThrough, d, a: self.register(n[0])?, b, c: u32::try_from(n[3]).ok()? }),
            _ => None,
        }
    }

    fn with_constant(&self, i: usize) -> Option<Inst> {
        let (constant, value) = (self.ops[i].operands[0], i32::try_from(self.ops[i].operands[1]).ok()?);
        let next = self.ops.get(i + 1)?;
        let o = next.operands.all();
        if next.bytecode == B::I32StoreMem && self.near && o[2] == 0 && o[1] == constant && o[0] != constant && self.passing(constant) {
            return Some(Inst { op: Op::StoreWord, d: 0, a: self.register(o[0])?, b: u32::from_ne_bytes(value.to_ne_bytes()), c: u32::try_from(o[3]).ok()? });
        }
        if next.operands.len() != 3 || o[2] != constant || o[1] == constant || !self.passing(constant) {
            return None;
        }
        let (to, from) = (self.register(o[0])?, self.register(o[1])?);
        let bits = |v: i32| u32::from_ne_bytes(v.to_ne_bytes());
        if let Some((wanted, target, more)) = self.jump_of(i + 2, o[0]) {
            let op = match next.bytecode {
                B::I32And if wanted => Some(Op::IfI32AndWord),
                B::I32And => Some(Op::IfNotI32AndWord),
                b => Op::compare(b, wanted).map(|(_, op)| op),
            };
            if let Some(op) = op {
                return Some(Inst { op, d: more + 1, a: from, b: bits(value), c: target });
            }
        }
        if let (B::I32Shl, Some(add)) = (next.bytecode, self.ops.get(i + 2)) {
            let (shifted, x) = (o[0], add.operands.all());
            if add.bytecode == B::I32Add && self.passing(shifted) && (x[1] == shifted) != (x[2] == shifted) {
                let other = if x[1] == shifted { x[2] } else { x[1] };
                return Some(Inst { op: Op::AddShifted, d: u16::try_from(value & 31).ok()?, a: self.register(x[0])?, b: self.register(other)?, c: from });
            }
        }
        let value = if matches!(next.bytecode, B::I32Sub | B::I64Sub) { value.checked_neg()? } else { value };
        if matches!(next.bytecode, B::I32Add | B::I32Sub) && to == from {
            let jump = self.ops.get(i + 2).filter(|d| d.bytecode == B::JumpIfNonZero && d.operands[0] == o[0]);
            if let Some(d) = jump {
                return Some(Inst { op: Op::AddWordIf, d: 2, a: to, b: bits(value), c: self.target(d, d.operands[1]) });
            }
        }
        Some(Inst { op: Op::word(next.bytecode)?, d: 1, a: to, b: from, c: bits(value) })
    }
}
