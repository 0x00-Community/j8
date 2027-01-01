//! WebAssembly's instructions as a language of jellygas. Their types are known, so nothing is speculated and nothing goes back: what is not machine
//! code here goes to the executor's callbacks (`WasmJitFunction`) over a register file on the stack.
//!
//! Memory 0's base and length and, for each number global the function uses, its address and its value are registers behind the function's own: a
//! callback, which may grow the memory, set a global or let the collector move the globals, defines them again.
//!
//! A register is a 64-bit word to the interpreter and has no type of its own. Its values here have the type of what computed them. A word from outside
//! is a `Rep::Word`: where it meets a value of a type it takes that type, and values of different types meet as `Rep::I64`.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op as Bc, WasmAtomicOp, WasmValType};
use j8executor::{WasmCtx, WasmJitFunction};
mod lanes;

use jellygas::{Access, Binary, Compare, Convert, Fact, Flow, Here, Language, Memory, Op, Rep, Source, Step, Unary, V};

/// The most runs of a jump table compared one by one whatever its targets.
const SEARCHED: usize = 16;

/// The bounds checks remembered on a path.
const CHECKS: usize = 32;

#[derive(Debug)]
pub struct Wasm;

impl Language for Wasm {
    type Node = Infallible;
    type Func = ();
    type Object = Infallible;
    type Assumption = Infallible;
}

/// Memory 0 is known to reach this many bytes past the value. It never shrinks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Within(V, u64);

impl Fact for Within {
    fn lasts(&self) -> bool {
        true
    }
}

/// What an instruction that only computes does with operands of a type.
#[derive(Clone, Copy)]
enum Does {
    Binary(Binary),
    Compare(Compare),
    /// With the operands exchanged.
    Turned(Compare),
    IsZero,
    Unary(Unary),
    Convert(Convert),
    /// A conversion that traps when the value does not fit.
    Fits(Convert),
    NotNull,
}

/// The type of the operands of an instruction that only computes, the type of what it gives, and what it does.
fn scalar(op: Bc) -> Option<(Rep, Rep, Does)> {
    use Bc as O;
    use Rep::{Bool, F32, F64, I32, I64};
    let same = |rep, does| Some((rep, rep, does));
    let binary = |rep, op| same(rep, Does::Binary(op));
    let unary = |rep, op| same(rep, Does::Unary(op));
    let is = |rep, op| Some((rep, Bool, Does::Compare(op)));
    let turned = |rep, op| Some((rep, Bool, Does::Turned(op)));
    let to = |from, to, how| Some((from, to, Does::Convert(how)));
    let fits = |from, to, how| Some((from, to, Does::Fits(how)));
    match op {
        O::Add32 => binary(I32, Binary::Add),
        O::Sub32 => binary(I32, Binary::Sub),
        O::Mul32 => binary(I32, Binary::Mul),
        O::DivS => binary(I32, Binary::Div),
        O::DivU => binary(I32, Binary::DivU),
        O::RemS => binary(I32, Binary::Rem),
        O::RemU => binary(I32, Binary::RemU),
        O::And32 => binary(I32, Binary::And),
        O::Or32 => binary(I32, Binary::Or),
        O::Xor32 => binary(I32, Binary::Xor),
        O::Shl32 => binary(I32, Binary::Shl),
        O::Sar32 => binary(I32, Binary::Shr),
        O::Shr32 => binary(I32, Binary::ShrU),
        O::Rotl => binary(I32, Binary::Rotl),
        O::Rotr => binary(I32, Binary::Rotr),
        O::Add64 => binary(I64, Binary::Add),
        O::Sub64 => binary(I64, Binary::Sub),
        O::Mul64 => binary(I64, Binary::Mul),
        O::DivS64 => binary(I64, Binary::Div),
        O::DivU64 => binary(I64, Binary::DivU),
        O::RemS64 => binary(I64, Binary::Rem),
        O::RemU64 => binary(I64, Binary::RemU),
        O::And64 => binary(I64, Binary::And),
        O::Or64 => binary(I64, Binary::Or),
        O::Xor64 => binary(I64, Binary::Xor),
        O::Shl64 => binary(I64, Binary::Shl),
        O::Sar64 => binary(I64, Binary::Shr),
        O::Shr64 => binary(I64, Binary::ShrU),
        O::Rotl64 => binary(I64, Binary::Rotl),
        O::Rotr64 => binary(I64, Binary::Rotr),
        O::FAdd => binary(F64, Binary::Add),
        O::FSub => binary(F64, Binary::Sub),
        O::FMul => binary(F64, Binary::Mul),
        O::FDiv => binary(F64, Binary::Div),
        O::FMin => binary(F64, Binary::Min),
        O::FMax => binary(F64, Binary::Max),
        O::FCopySign => binary(F64, Binary::CopySign),
        O::F32Add => binary(F32, Binary::Add),
        O::F32Sub => binary(F32, Binary::Sub),
        O::F32Mul => binary(F32, Binary::Mul),
        O::F32Div => binary(F32, Binary::Div),
        O::F32Min => binary(F32, Binary::Min),
        O::F32Max => binary(F32, Binary::Max),
        O::F32CopySign => binary(F32, Binary::CopySign),
        O::Clz => unary(I32, Unary::Clz),
        O::Ctz => unary(I32, Unary::Ctz),
        O::Popcnt => unary(I32, Unary::Popcnt),
        O::Sext8 => unary(I32, Unary::Sext8),
        O::Sext16 => unary(I32, Unary::Sext16),
        O::Clz64 => unary(I64, Unary::Clz),
        O::Ctz64 => unary(I64, Unary::Ctz),
        O::Popcnt64 => unary(I64, Unary::Popcnt),
        O::Sext8To64 => unary(I64, Unary::Sext8),
        O::Sext16To64 => unary(I64, Unary::Sext16),
        O::Sext32To64 => unary(I64, Unary::Sext32),
        O::FNeg => unary(F64, Unary::Neg),
        O::FAbs => unary(F64, Unary::Abs),
        O::FSqrt => unary(F64, Unary::Sqrt),
        O::FCeil => unary(F64, Unary::Ceil),
        O::FFloor => unary(F64, Unary::Floor),
        O::FTrunc => unary(F64, Unary::Trunc),
        O::FNearest => unary(F64, Unary::Nearest),
        O::F32Neg => unary(F32, Unary::Neg),
        O::F32Abs => unary(F32, Unary::Abs),
        O::F32Sqrt => unary(F32, Unary::Sqrt),
        O::F32Ceil => unary(F32, Unary::Ceil),
        O::F32Floor => unary(F32, Unary::Floor),
        O::F32Trunc => unary(F32, Unary::Trunc),
        O::F32Nearest => unary(F32, Unary::Nearest),
        O::Eqz => Some((I32, Bool, Does::IsZero)),
        O::Eqz64 | O::RefIsNull => Some((I64, Bool, Does::IsZero)),
        O::RefAsNonNull => same(I64, Does::NotNull),
        O::Seq32 => is(I32, Compare::Eq),
        O::Sne32 => is(I32, Compare::Ne),
        O::Slt32 => is(I32, Compare::Lt),
        O::SltU => is(I32, Compare::LtU),
        O::Sle32 => is(I32, Compare::Le),
        O::SleU => is(I32, Compare::LeU),
        O::Sgt32 => turned(I32, Compare::Lt),
        O::SgtU => turned(I32, Compare::LtU),
        O::Sge32 => turned(I32, Compare::Le),
        O::SgeU => turned(I32, Compare::LeU),
        O::Seq64 | O::RefEq => is(I64, Compare::Eq),
        O::Sne64 => is(I64, Compare::Ne),
        O::Slt64 => is(I64, Compare::Lt),
        O::SltU64 => is(I64, Compare::LtU),
        O::Sle64 => is(I64, Compare::Le),
        O::SleU64 => is(I64, Compare::LeU),
        O::Sgt64 => turned(I64, Compare::Lt),
        O::SgtU64 => turned(I64, Compare::LtU),
        O::Sge64 => turned(I64, Compare::Le),
        O::SgeU64 => turned(I64, Compare::LeU),
        O::FEq => is(F64, Compare::Eq),
        O::FNe => is(F64, Compare::Ne),
        O::FLt => is(F64, Compare::Lt),
        O::FLe => is(F64, Compare::Le),
        O::FGt => turned(F64, Compare::Lt),
        O::FGe => turned(F64, Compare::Le),
        O::F32Eq => is(F32, Compare::Eq),
        O::F32Ne => is(F32, Compare::Ne),
        O::F32Lt => is(F32, Compare::Lt),
        O::F32Le => is(F32, Compare::Le),
        O::F32Gt => turned(F32, Compare::Lt),
        O::F32Ge => turned(F32, Compare::Le),
        O::WrapI64 => to(I64, I32, Convert::Bits),
        O::ExtendI32U => to(I32, I64, Convert::Bits),
        O::ExtendI32S => to(I32, I64, Convert::Sext),
        O::I32ReinterpretF32 => to(F32, I32, Convert::Bits),
        O::F32ReinterpretI32 => to(I32, F32, Convert::Bits),
        O::I64ReinterpretF64 => to(F64, I64, Convert::Bits),
        O::F64ReinterpretI64 => to(I64, F64, Convert::Bits),
        O::F32SConvertI32 => to(I32, F32, Convert::IntToFloat),
        O::F32UConvertI32 => to(I32, F32, Convert::UintToFloat),
        O::F64SConvertI32 => to(I32, F64, Convert::IntToFloat),
        O::F64UConvertI32 => to(I32, F64, Convert::UintToFloat),
        O::F32SConvertI64 => to(I64, F32, Convert::IntToFloat),
        O::F32UConvertI64 => to(I64, F32, Convert::UintToFloat),
        O::F64SConvertI64 => to(I64, F64, Convert::IntToFloat),
        O::F64UConvertI64 => to(I64, F64, Convert::UintToFloat),
        O::F32ConvertF64 => to(F64, F32, Convert::Float),
        O::F64ConvertF32 => to(F32, F64, Convert::Float),
        O::I32SConvertSatF32 => to(F32, I32, Convert::FloatToInt),
        O::I32UConvertSatF32 => to(F32, I32, Convert::FloatToUint),
        O::I32SConvertSatF64 => to(F64, I32, Convert::FloatToInt),
        O::I32UConvertSatF64 => to(F64, I32, Convert::FloatToUint),
        O::I64SConvertSatF32 => to(F32, I64, Convert::FloatToInt),
        O::I64UConvertSatF32 => to(F32, I64, Convert::FloatToUint),
        O::I64SConvertSatF64 => to(F64, I64, Convert::FloatToInt),
        O::I64UConvertSatF64 => to(F64, I64, Convert::FloatToUint),
        O::I32SConvertF32 => fits(F32, I32, Convert::FloatToInt),
        O::I32UConvertF32 => fits(F32, I32, Convert::FloatToUint),
        O::I32SConvertF64 => fits(F64, I32, Convert::FloatToInt),
        O::I32UConvertF64 => fits(F64, I32, Convert::FloatToUint),
        O::I64SConvertF32 => fits(F32, I64, Convert::FloatToInt),
        O::I64UConvertF32 => fits(F32, I64, Convert::FloatToUint),
        O::I64SConvertF64 => fits(F64, I64, Convert::FloatToInt),
        O::I64UConvertF64 => fits(F64, I64, Convert::FloatToUint),
        _ => None,
    }
}

/// What a load or a store touches, the type of the value, and whether it is a store.
fn access(op: Bc) -> Option<(Access, Rep, bool)> {
    let (bytes, signed, rep, store) = match op {
        Bc::I32Load => (4, false, Rep::I32, false),
        Bc::I64Load => (8, false, Rep::I64, false),
        Bc::F32Load => (4, false, Rep::F32, false),
        Bc::F64Load => (8, false, Rep::F64, false),
        Bc::I32Load8S => (1, true, Rep::I32, false),
        Bc::I32Load8U => (1, false, Rep::I32, false),
        Bc::I32Load16S => (2, true, Rep::I32, false),
        Bc::I32Load16U => (2, false, Rep::I32, false),
        Bc::I64Load8S => (1, true, Rep::I64, false),
        Bc::I64Load8U => (1, false, Rep::I64, false),
        Bc::I64Load16S => (2, true, Rep::I64, false),
        Bc::I64Load16U => (2, false, Rep::I64, false),
        Bc::I64Load32S => (4, true, Rep::I64, false),
        Bc::I64Load32U => (4, false, Rep::I64, false),
        Bc::I32Store => (4, false, Rep::I32, true),
        Bc::I64Store => (8, false, Rep::I64, true),
        Bc::F32Store => (4, false, Rep::F32, true),
        Bc::F64Store => (8, false, Rep::F64, true),
        Bc::I32Store8 => (1, false, Rep::I32, true),
        Bc::I32Store16 => (2, false, Rep::I32, true),
        Bc::I64Store8 => (1, false, Rep::I64, true),
        Bc::I64Store16 => (2, false, Rep::I64, true),
        Bc::I64Store32 => (4, false, Rep::I64, true),
        _ => return None,
    };
    Some((Access { bytes, signed, ..Access::WORD }, rep, store))
}

/// A function and the registers it has here besides its own.
#[derive(Clone, Copy)]
pub struct WasmSource<'e> {
    f: &'e WasmJitFunction,
    /// The function's own registers.
    n: usize,
    /// The number globals it uses.
    cells: &'e [u32],
    /// It is entered in its loops, with every register in `io`.
    looped: bool,
}

type At<'h, 'e> = Here<'h, WasmSource<'e>>;
type R<T> = Result<T, String>;

/// The other number globals of a type, as registers.
type Cells = Vec<(usize, usize)>;

impl<'e> WasmSource<'e> {
    /// The number globals `f` uses, which `new` takes.
    pub fn cells(f: &WasmJitFunction) -> Vec<u32> {
        let used = f.code().insns.iter().filter(|w| matches!(w.op(), Some(Bc::GlobalGet | Bc::GlobalSet)) && Self::numeric(f, w.imm32()).is_some());
        used.map(|w| w.imm32()).collect::<BTreeSet<_>>().into_iter().collect()
    }

    pub fn new(f: &'e WasmJitFunction, cells: &'e [u32], looped: bool) -> Self {
        Self { f, n: f.registers.max(f.params) as usize, cells, looped }
    }

    /// The heads of the loops.
    pub fn heads(&self) -> Vec<u32> {
        let targets = (0..).zip(&self.f.code().insns).flat_map(|(pc, _)| self.targets(pc).into_iter().filter(move |&t| t <= pc));
        targets.collect::<BTreeSet<_>>().into_iter().collect()
    }

    fn insn(&self, pc: u32) -> Insn {
        self.f.code().insns[pc as usize]
    }

    fn at(pc: u32, off: i32) -> u32 {
        pc.checked_add_signed(off).unwrap_or(u32::MAX)
    }

    fn cases(&self, w: Insn) -> &'e [u32] {
        match self.f.code().constants.get(usize::from(w.b())) {
            Some(Constant::JumpTable(t)) => t,
            _ => &[],
        }
    }

    /// Where the instruction goes besides the next one.
    fn targets(&self, pc: u32) -> Vec<u32> {
        let w = self.insn(pc);
        let Some(op) = w.op() else { return Vec::new() };
        match op {
            _ if Self::throws(op) => self.landings(pc).0,
            Bc::JumpLong => vec![Self::at(pc, w.imm32().cast_signed())],
            Bc::JumpTable32 => self.cases(w).iter().filter(|&&o| o != u32::MAX).map(|o| Self::at(pc, o.cast_signed())).collect(),
            _ if op.spec().fmt() == Fmt::B && op.spec().args()[2] == Arg::Off => vec![Self::at(pc, i32::from(w.off()))],
            _ => Vec::new(),
        }
    }

    /// Whether something may be thrown at the instruction that its own function catches.
    fn throws(op: Bc) -> bool {
        matches!(op, Bc::CallFunction | Bc::CallIndirect | Bc::CallRef | Bc::ThrowTag | Bc::ThrowRef)
    }

    /// Where what is thrown at `pc` may be caught, in order, and the first register that may get something of it.
    fn landings(&self, pc: u32) -> (Vec<u32>, usize) {
        let catches = || self.f.handlers().iter().filter(|h| h.start <= pc && pc < h.end).flat_map(|h| h.catches.iter());
        let targets: BTreeSet<_> = catches().map(|c| c.target).collect();
        (targets.into_iter().collect(), catches().map(|c| c.land as usize).min().unwrap_or(self.n).min(self.n))
    }

    /// Whether the next instruction can come after this one.
    fn falls(op: Bc) -> bool {
        !matches!(op, Bc::Jump | Bc::JumpLong | Bc::ReturnN | Bc::Unreachable | Bc::ReturnCall | Bc::ReturnCallIndirect | Bc::ReturnCallRef | Bc::ThrowTag | Bc::ThrowRef)
    }

    // ---- registers ----

    fn mem_base(&self) -> usize {
        self.n
    }

    fn mem_len(&self) -> usize {
        self.n + 1
    }

    /// The status of a call.
    fn status(&self) -> usize {
        self.n + 2
    }

    /// The registers of the address and the value of number global `g`.
    fn cell(&self, g: u32) -> Option<(usize, usize)> {
        let i = self.cells.binary_search(&g).ok()?;
        Some((self.n + 3 + 2 * i, self.n + 4 + 2 * i))
    }

    /// The type of global `g` when it is a number, whose word machine code reaches in place.
    fn numeric(f: &WasmJitFunction, g: u32) -> Option<Rep> {
        match f.globals().get(g as usize)? {
            WasmValType::I32 => Some(Rep::I32),
            WasmValType::I64 => Some(Rep::I64),
            WasmValType::F32 => Some(Rep::F32),
            WasmValType::F64 => Some(Rep::F64),
            WasmValType::V128 | WasmValType::Ref(_) => None,
        }
    }

    /// The registers global `g` takes from `d` on: a `v128` has two.
    fn span(&self, g: u32, d: usize) -> core::ops::Range<usize> {
        let wide = matches!(self.f.globals().get(g as usize), Some(WasmValType::V128));
        d..(d + 1 + usize::from(wide)).min(self.n)
    }

    /// The other number globals of the type of `g`: two imports may be the same global.
    fn aliases(&self, g: u32) -> Cells {
        let same = |&&h: &&u32| h != g && Self::numeric(self.f, h) == Self::numeric(self.f, g);
        self.cells.iter().filter(same).filter_map(|&h| self.cell(h)).collect()
    }

    /// The argument registers of a call.
    fn window(op: Bc, w: Insn) -> Option<core::ops::Range<usize>> {
        let (a, b) = (usize::from(w.a()), usize::from(w.b()));
        match op {
            Bc::CallFunction => Some(b..b + a),
            Bc::CallIndirect | Bc::CallRef => Some(b..b + a + 1),
            _ => None,
        }
    }

    /// The registers an atomic operator takes its operands from, and whether the first of them gets a result.
    fn atomic(&self, op: Bc, w: Insn) -> Option<(core::ops::Range<usize>, bool)> {
        let Some(Constant::Atomic(does)) = (op == Bc::MemoryAtomic).then(|| self.f.code().constants.get(usize::from(w.d())))? else { return None };
        let n = match does.op {
            WasmAtomicOp::Fence => 0,
            WasmAtomicOp::Load => 1,
            WasmAtomicOp::Wait | WasmAtomicOp::CompareExchange => 3,
            _ => 2,
        };
        let base = usize::from(w.b());
        Some((base..base + n, !matches!(does.op, WasmAtomicOp::Fence | WasmAtomicOp::Store)))
    }

    /// The access of a load or a store machine code does itself (memory 0, a known index width), and its offset.
    fn access(&self, op: Bc, w: Insn) -> Option<(Access, Rep, bool, u64)> {
        self.f.memory64?;
        let (op, offset) = match (op, self.f.code().constants.get(usize::from(w.b()))) {
            (Bc::MemLoad | Bc::MemStore, Some(Constant::MemArg(m))) if m.memory == 0 => (m.op, m.offset),
            _ => (op, w.b().into()),
        };
        access(op).map(|(access, rep, store)| (access, rep, store, offset))
    }

    // ---- values ----

    fn bits(h: &mut At<'_, 'e>, rep: Rep, bits: u64) -> V {
        h.push(Op::Bits(Self::narrow(rep, bits)), rep)
    }

    fn narrow(rep: Rep, bits: u64) -> u64 {
        if matches!(rep, Rep::I32 | Rep::F32) { bits & 0xFFFF_FFFF } else { bits }
    }

    fn known(h: &At<'_, 'e>, v: V) -> Option<u64> {
        match h.graph().inst(v).op {
            Op::Bits(k) => Some(k),
            _ => None,
        }
    }

    fn rep(h: &At<'_, 'e>, v: V) -> Rep {
        h.graph().inst(v).rep
    }

    /// The bits of `v` as a value of type `rep`.
    fn cast(h: &mut At<'_, 'e>, v: V, rep: Rep) -> V {
        let have = Self::rep(h, v);
        if have == rep {
            return v;
        }
        match h.graph().inst(v).op {
            Op::Bits(k) => Self::bits(h, rep, k),
            // Nothing was lost on the way there
            Op::Convert(Convert::Bits, x) if Self::rep(h, x) == rep && (matches!(have, Rep::I64 | Rep::F64 | Rep::Word) || matches!(rep, Rep::I32 | Rep::F32)) => x,
            _ => h.push(Op::Convert(Convert::Bits, v), rep),
        }
    }

    fn read(h: &mut At<'_, 'e>, r: usize, rep: Rep) -> V {
        Self::cast(h, h.get(r), rep)
    }

    /// Puts `v` in register `r`; a comparison's flag as 0 / 1.
    fn put(h: &mut At<'_, 'e>, r: usize, v: V) {
        let v = if Self::rep(h, v) == Rep::Bool { h.push(Op::Convert(Convert::Bits, v), Rep::I32) } else { v };
        h.set(r, v);
    }

    fn is(h: &mut At<'_, 'e>, op: Compare, a: V, b: V) -> V {
        h.push(Op::Compare(op, a, b), Rep::Bool)
    }

    fn is_not_zero(h: &mut At<'_, 'e>, v: V) -> V {
        let zero = Self::bits(h, Self::rep(h, v), 0);
        Self::is(h, Compare::Ne, v, zero)
    }

    /// Whether the `i32` in register `r` is not 0.
    fn flag(h: &mut At<'_, 'e>, r: usize) -> V {
        let v = Self::read(h, r, Rep::I32);
        match h.graph().inst(v).op {
            Op::Convert(Convert::Bits, x) if Self::rep(h, x) == Rep::Bool => x,
            _ => Self::is_not_zero(h, v),
        }
    }

    fn binary(h: &mut At<'_, 'e>, op: Binary, a: V, b: V) -> V {
        h.push(Op::Binary(op, a, b), Self::rep(h, a))
    }

    // ---- memory of the machine ----

    /// The offset of word `i`.
    fn word_at(i: usize) -> R<i32> {
        i32::try_from(i * 8).map_err(|e| format!("word {i}: {e}"))
    }

    /// A word whose type nothing here says.
    fn load_word(h: &mut At<'_, 'e>, base: V, off: i32) -> V {
        h.push(Op::Load(Access::WORD, base, off), Rep::Word)
    }

    fn store_word(h: &mut At<'_, 'e>, base: V, off: i32, v: V) {
        h.push(Op::Store(Access::WORD, base, off, v), Rep::None);
    }

    fn ctx(h: &mut At<'_, 'e>) -> V {
        h.push(Op::Param(0), Rep::I64)
    }

    fn io(h: &mut At<'_, 'e>) -> V {
        h.push(Op::Param(1), Rep::I64)
    }

    /// A word of the context.
    fn context(h: &mut At<'_, 'e>, off: i32) -> V {
        let cx = Self::ctx(h);
        h.push(Op::Load(Access::WORD, cx, off), Rep::I64)
    }

    /// The address of a register in the register file.
    fn file(&self, h: &mut At<'_, 'e>, r: usize) -> R<V> {
        let index = |r: usize| u32::try_from(r).map_err(|e| format!("r{r}: {e}"));
        h.reserve(index(self.f.filed + WasmCtx::HELD_WORDS)?);
        Ok(h.push(Op::Reserved(index(r)?), Rep::I64))
    }

    /// Writes registers to the register file.
    fn spill(&self, h: &mut At<'_, 'e>, rs: impl Iterator<Item = usize>) -> R<()> {
        for r in rs {
            let v = Self::read(h, r, Rep::I64);
            let p = self.file(h, r)?;
            Self::store_word(h, p, 0, v);
        }
        Ok(())
    }

    /// Reads registers back from the register file; those nothing reads later leave no code.
    fn unspill(&self, h: &mut At<'_, 'e>, rs: impl Iterator<Item = usize>) -> R<()> {
        for r in rs {
            let p = self.file(h, r)?;
            let v = Self::load_word(h, p, 0);
            h.set(r, v);
        }
        Ok(())
    }

    /// Defines the registers that are not the function's own from the context, or only those that are `live`.
    fn reload(&self, h: &mut At<'_, 'e>, live: bool) -> R<()> {
        let wanted = |h: &At<'_, 'e>, r| !live || h.is_live(r);
        if self.f.memory64.is_some() {
            for (r, off) in [(self.mem_base(), WasmCtx::MEM_BASE), (self.mem_len(), WasmCtx::MEM_LEN)] {
                if wanted(h, r) {
                    let v = Self::context(h, off);
                    h.set(r, v);
                }
            }
        }
        let mut table = None;
        for &g in self.cells {
            let (Some((address, value)), Some(rep)) = (self.cell(g), Self::numeric(self.f, g)) else { return Err(format!("global {g} is no number")) };
            let (want_address, want_value) = (wanted(h, address), wanted(h, value));
            if !(want_address || want_value) {
                continue;
            }
            let table = match table {
                Some(t) => t,
                None => *table.insert(Self::context(h, WasmCtx::GLOBALS)),
            };
            let p = h.push(Op::Load(Access::WORD, table, Self::word_at(g as usize)?), Rep::I64);
            if want_address {
                h.set(address, p);
            }
            if want_value {
                let v = h.push(Op::Load(Self::whole(rep), p, 0), rep);
                h.set(value, v);
            }
        }
        Ok(())
    }

    /// The access of a whole value.
    fn whole(rep: Rep) -> Access {
        Access { bytes: if matches!(rep, Rep::I32 | Rep::F32) { 4 } else { 8 }, ..Access::WORD }
    }

    // ---- calls ----

    fn callback(h: &mut At<'_, 'e>, address: u64, args: &[V]) -> V {
        let at = Self::bits(h, Rep::I64, address);
        let cx = Self::ctx(h);
        h.push(Op::Call(at, [&[cx], args].concat(), Memory::ALL), Rep::I64)
    }

    /// Leaves with the status of a callback unless it returned.
    fn check(h: &mut At<'_, 'e>, status: V) -> R<()> {
        let ok = Self::bits(h, Rep::I64, WasmCtx::RETURNED);
        let ok = Self::is(h, Compare::Eq, status, ok);
        h.return_unless(ok, |_| Ok(status))
    }

    /// The interpreter runs the instruction over the register file.
    fn interpret(&self, h: &mut At<'_, 'e>) -> R<()> {
        let s = self.stepped(h)?;
        Self::check(h, s)
    }

    /// The same; the status.
    fn stepped(&self, h: &mut At<'_, 'e>) -> R<V> {
        let pc = Self::bits(h, Rep::I64, h.pc().into());
        let regs = self.file(h, 0)?;
        let code = Self::bits(h, Rep::I64, self.f.this);
        Ok(Self::callback(h, self.f.step, &[pc, regs, code]))
    }

    /// Hands the instruction to the interpreter with all registers.
    fn step_out(&self, h: &mut At<'_, 'e>) -> R<()> {
        self.spill(h, 0..self.n)?;
        self.interpret(h)?;
        self.reload(h, false)?;
        self.unspill(h, 0..self.n)
    }

    /// Moves a reference or a `v128` between global `g` and the register file at `d`.
    fn global_callback(&self, h: &mut At<'_, 'e>, d: usize, g: u32, set: bool) -> R<()> {
        let index = Self::bits(h, Rep::I64, g.into());
        let regs = self.file(h, d)?;
        let set = Self::bits(h, Rep::I64, set.into());
        Self::callback(h, self.f.global, &[index, regs, set]);
        Ok(())
    }

    /// Has the collector find the references there are during the call the instruction makes: in the register file, which a `Held` behind it says of.
    fn hold(&self, h: &mut At<'_, 'e>, held: &[usize]) -> R<()> {
        self.spill(h, held.iter().copied())?;
        let (outer, pc, code) = (Self::context(h, WasmCtx::HELD), Self::bits(h, Rep::I64, h.pc().into()), Self::bits(h, Rep::I64, self.f.this));
        for (i, word) in (0..WasmCtx::HELD_WORDS).zip([outer, pc, code]) {
            let at = self.file(h, self.f.filed + i)?;
            Self::store_word(h, at, 0, word);
        }
        let (cx, here) = (Self::ctx(h), self.file(h, self.f.filed)?);
        Self::store_word(h, cx, WasmCtx::HELD, here);
        Ok(())
    }

    /// Ends it once the call is over, and takes the references from where the collector may have written others.
    fn let_go(&self, h: &mut At<'_, 'e>, held: &[usize]) -> R<()> {
        let here = self.file(h, self.f.filed)?;
        let (outer, cx) = (h.push(Op::Load(Access::WORD, here, 0), Rep::I64), Self::ctx(h));
        Self::store_word(h, cx, WasmCtx::HELD, outer);
        self.unspill(h, held.iter().copied())
    }

    fn call(&self, h: &mut At<'_, 'e>, op: Bc, w: Insn) -> R<Flow<Self>> {
        let held: Vec<usize> = self.f.references().during(h.pc()).collect();
        if !held.is_empty() {
            self.hold(h, &held)?;
        }
        let window = Self::window(op, w).ok_or("no call")?;
        let from = window.start;
        let s = if op == Bc::CallFunction {
            self.call_function(h, w.d().into(), window)?
        } else {
            let (address, what) = match self.f.code().constants.get(usize::from(w.d())) {
                Some(&Constant::Indirect { table, ty }) if op == Bc::CallIndirect => (self.f.indirect, (u64::from(table) << 32) | u64::from(ty)),
                _ if op == Bc::CallRef => (self.f.call_ref, 0),
                _ => return Err("a call of nothing".into()),
            };
            self.spill(h, window.clone())?;
            let what = Self::bits(h, Rep::I64, what);
            let callee = Self::read(h, window.end - 1, Rep::I64);
            let args = self.file(h, from)?;
            Self::callback(h, address, &[what, callee, args])
        };
        if !held.is_empty() {
            self.let_go(h, &held)?;
        }
        // What lies above the window belongs to the callee; the results are at its start.
        let (targets, first) = self.landings(h.pc());
        if targets.is_empty() {
            Self::check(h, s)?;
            self.reload(h, false)?;
            self.unspill(h, from..self.n)?;
            return Ok(Flow::Next);
        }
        let (status, returned) = (self.status(), Self::bits(h, Rep::I64, WasmCtx::RETURNED));
        let returned = Self::is(h, Compare::Eq, s, returned);
        // A register that a handler gets something in may hold what is of another type when nothing is thrown, and both ways come together below.
        for r in first..from {
            let word = Self::read(h, r, Rep::Word);
            h.set(r, word);
        }
        let goes_on = |h: &mut At<'_, 'e>| {
            self.reload(h, false)?;
            self.unspill(h, from..self.n)?;
            let none = Self::bits(h, Rep::I64, 0);
            h.set(status, none);
            Ok(())
        };
        let lands = |h: &mut At<'_, 'e>| {
            let to = self.catch(h, s, from)?;
            h.set(status, to);
            Ok(())
        };
        h.either(returned, goes_on, lands)?;
        let next = h.pc() + 1;
        Ok(Self::landed(h, h.get(status), (0, next), &targets))
    }

    /// Which handler gets what the instruction threw, by the number of its first instruction and one more, with the registers as it finds them; the function ends
    /// with `status` when none does, or when that is another than `THREW`. The registers from `filed` on are in the register file.
    fn catch(&self, h: &mut At<'_, 'e>, status: V, filed: usize) -> R<V> {
        let thrown = Self::bits(h, Rep::I64, WasmCtx::THREW);
        let thrown = Self::is(h, Compare::Eq, status, thrown);
        h.return_unless(thrown, |_| Ok(status))?;
        // One handler may get registers that another one has its values in.
        let (_, first) = self.landings(h.pc());
        self.spill(h, first..filed.max(first))?;
        let (pc, regs, code) = (Self::bits(h, Rep::I64, h.pc().into()), self.file(h, 0)?, Self::bits(h, Rep::I64, self.f.this));
        let to = Self::callback(h, self.f.caught, &[pc, regs, code]);
        let some = Self::is_not_zero(h, to);
        h.return_unless(some, |_| Ok(status))?;
        self.reload(h, false)?;
        self.unspill(h, first..self.n)?;
        Ok(to)
    }

    /// Goes where `to`, as `catch` gives it, says, and by `zero` when that is 0.
    fn landed(h: &mut At<'_, 'e>, to: V, zero: (u32, u32), targets: &[u32]) -> Flow<Self> {
        if let &[target] = targets {
            let some = Self::is_not_zero(h, to);
            return Flow::Branch(some, target, zero.1);
        }
        let to = Self::cast(h, to, Rep::I32);
        Flow::Switch(to, core::iter::once(zero).chain(targets.iter().map(|&t| (t + 1, t))).collect())
    }

    /// Throws by the interpreter.
    fn throw(&self, h: &mut At<'_, 'e>) -> R<Flow<Self>> {
        self.spill(h, 0..self.n)?;
        let status = self.stepped(h)?;
        let (targets, _) = self.landings(h.pc());
        let Some(&first) = targets.first() else { return Ok(Flow::Return(status)) };
        let to = self.catch(h, status, 0)?;
        Ok(if targets.len() == 1 { Flow::Jump(first) } else { Self::landed(h, to, (0, first), &targets) })
    }

    /// A call of function `index` through `call`, the arguments in the register file.
    fn call_out(&self, h: &mut At<'_, 'e>, index: u64, window: core::ops::Range<usize>) -> R<V> {
        let from = window.start;
        self.spill(h, window)?;
        let i = Self::bits(h, Rep::I64, index);
        let args = self.file(h, from)?;
        Ok(Self::callback(h, self.f.call, &[i, args]))
    }

    /// A call to function `index`: straight into its machine code when it is this module's, has some and the native stack is above `WasmCtx::limit`;
    /// else through `call`.
    fn call_function(&self, h: &mut At<'_, 'e>, index: u64, window: core::ops::Range<usize>) -> R<V> {
        if index < self.f.imports.into() {
            return self.call_out(h, index, window);
        }
        let status = self.status();
        let cell = Self::bits(h, Rep::I64, self.f.entries + index * 8);
        let entry = h.push(Op::Load(Access::WORD, cell, 0), Rep::I64);
        let slow = |h: &mut At<'_, 'e>| {
            let s = self.call_out(h, index, window.clone())?;
            h.set(status, s);
            Ok(())
        };
        let fast = |h: &mut At<'_, 'e>| {
            let from = window.start;
            self.spill(h, (from + WasmCtx::PARAMS).min(window.end)..window.end)?;
            let mut args = vec![Self::ctx(h), self.file(h, from)?];
            // The callee reads no more parameter registers than the window has words.
            args.extend(window.clone().take(WasmCtx::PARAMS).map(|r| Self::read(h, r, Rep::I64)));
            let s = h.push(Op::Call(entry, args, Memory::ALL), Rep::I64);
            h.set(status, s);
            Ok(())
        };
        let some = Self::is_not_zero(h, entry);
        let shallow = |h: &mut At<'_, 'e>| {
            let (limit, here) = (Self::context(h, WasmCtx::LIMIT), self.file(h, 0)?);
            let room = Self::is(h, Compare::LeU, limit, here);
            h.either(room, fast, slow)
        };
        h.either(some, shallow, slow)?;
        Ok(h.get(status))
    }

    // ---- instructions ----

    /// An instruction that only computes, after the checks of one that traps.
    fn compute(h: &mut At<'_, 'e>, (from, to, does): (Rep, Rep, Does), a: V, b: Option<V>) -> R<V> {
        let second = || b.ok_or("no second operand");
        Ok(match does {
            Does::Binary(op) => {
                let mut b = second()?;
                if from == Rep::I32 || from == Rep::I64 {
                    b = Self::divisor(h, op, from, a, b)?;
                }
                h.push(Op::Binary(op, a, b), to)
            }
            Does::Compare(op) => Self::is(h, op, a, second()?),
            Does::Turned(op) => Self::is(h, op, second()?, a),
            Does::IsZero => {
                let zero = Self::bits(h, from, 0);
                Self::is(h, Compare::Eq, a, zero)
            }
            Does::Unary(op) => h.push(Op::Unary(op, a), to),
            Does::Convert(Convert::Bits) => Self::cast(h, a, to),
            Does::Convert(how) => h.push(Op::Convert(how, a), to),
            Does::Fits(how) => {
                Self::convertible(h, how == Convert::FloatToInt, from, to, a)?;
                h.push(Op::Convert(how, a), to)
            }
            Does::NotNull => {
                let zero = Self::bits(h, from, 0);
                let null = Self::is(h, Compare::Eq, a, zero);
                h.stop_if(null, WasmCtx::NULL_REFERENCE)?;
                a
            }
        })
    }

    /// What to divide `a` by for `b`, once that cannot trap; `b` when `op` is no division.
    fn divisor(h: &mut At<'_, 'e>, op: Binary, rep: Rep, a: V, b: V) -> R<V> {
        if !matches!(op, Binary::Div | Binary::DivU | Binary::Rem | Binary::RemU) {
            return Ok(b);
        }
        let known = Self::known(h, b);
        if known.is_none_or(|k| k == 0) {
            let zero = Self::bits(h, rep, 0);
            let zero = Self::is(h, Compare::Eq, b, zero);
            h.stop_if(zero, WasmCtx::DIVIDE_BY_ZERO)?;
        }
        // A known divisor other than -1 cannot overflow.
        if matches!(op, Binary::DivU | Binary::RemU) || known.is_some_and(|k| k != Self::narrow(rep, u64::MAX)) {
            return Ok(b);
        }
        let minus_one = Self::bits(h, rep, u64::MAX);
        let minus = Self::is(h, Compare::Eq, b, minus_one);
        if op == Binary::Rem {
            // `x rem -1` is 0, as `x rem 1` is, which does not overflow.
            let one = Self::bits(h, rep, 1);
            return Ok(h.push(Op::Select(minus, one, b), rep));
        }
        let min = Self::bits(h, rep, if rep == Rep::I64 { 1 << 63 } else { 1 << 31 });
        let least = Self::is(h, Compare::Eq, a, min);
        let no = Self::bits(h, Rep::Bool, 0);
        let over = h.push(Op::Select(minus, least, no), Rep::Bool);
        h.stop_if(over, WasmCtx::OVERFLOW)?;
        Ok(b)
    }

    /// Traps unless the float `x` truncates to a value of the integer type `to`.
    fn convertible(h: &mut At<'_, 'e>, signed: bool, from: Rep, to: Rep, x: V) -> R<()> {
        let width = if to == Rep::I32 { 32 } else { 64 };
        // What fits is strictly between `low` and `high`: both are exact in either float type.
        let high = 2f64.powi(if signed { width - 1 } else { width });
        let min = if signed { -high } else { 0.0 };
        let single = from == Rep::F32;
        // The largest float whose truncation is below `min`: `min - 1` when the type holds it.
        #[expect(clippy::cast_possible_truncation, reason = "a power of two")]
        let narrow = |v: f64| v as f32;
        let low = if single {
            let m = narrow(min);
            f64::from(if (m - 1.0).to_bits() == m.to_bits() { m.next_down() } else { m - 1.0 })
        } else if (min - 1.0).to_bits() == min.to_bits() {
            min.next_down()
        } else {
            min - 1.0
        };
        let nan = Self::is(h, Compare::Ne, x, x);
        h.stop_if(nan, WasmCtx::INVALID_CONVERSION)?;
        let bits = |v: f64| if single { u64::from(narrow(v).to_bits()) } else { v.to_bits() };
        let (low, high) = (Self::bits(h, from, bits(low)), Self::bits(h, from, bits(high)));
        let under = Self::is(h, Compare::Le, x, low);
        h.stop_if(under, WasmCtx::OVERFLOW)?;
        let over = Self::is(h, Compare::Le, high, x);
        h.stop_if(over, WasmCtx::OVERFLOW)
    }

    /// Traps when `end` is above the `limit` that a length of memory 0 gives. A shared one may have become longer than it was here.
    fn within(&self, h: &mut At<'_, 'e>, end: V, [above, within]: [Compare; 2], limit: impl Fn(&mut At<'_, 'e>, V) -> V) -> R<()> {
        let most = limit(h, h.get(self.mem_len()));
        if !self.f.shared {
            let out = Self::is(h, above, most, end);
            return h.stop_if(out, WasmCtx::OUT_OF_BOUNDS);
        }
        let fits = Self::is(h, within, end, most);
        h.unless(fits, |h| {
            let len = Self::callback(h, self.f.length, &[]);
            h.set(self.mem_len(), len);
            let most = limit(h, len);
            let out = Self::is(h, above, most, end);
            h.stop_if(out, WasmCtx::OUT_OF_BOUNDS)
        })
    }

    /// The base and offset of an access of `size` bytes at `[a + offset]`, bounds checked.
    fn address(&self, h: &mut At<'_, 'e>, a: usize, offset: u64, size: u8) -> R<(V, i32)> {
        let base = h.get(self.mem_base());
        if self.f.memory64 == Some(true) {
            // The sums may overflow.
            let i = Self::read(h, a, Rep::I64);
            let mut end = i;
            let mut at = i;
            for n in [offset, u64::from(size)] {
                at = end;
                let n = Self::bits(h, Rep::I64, n);
                end = Self::binary(h, Binary::Add, at, n);
                let wraps = Self::is(h, Compare::LtU, end, at);
                h.stop_if(wraps, WasmCtx::OUT_OF_BOUNDS)?;
            }
            self.within(h, end, [Compare::LtU, Compare::LeU], |_, len| len)?;
            return Ok((Self::binary(h, Binary::Add, base, at), 0));
        }
        // A 32-bit index: `index + offset + size` cannot overflow and the length is below 2^63, so
        // `index > length - (offset + size)` (signed) is the check. The memory never shrinks: once is enough.
        let index = h.get(a);
        let i = Self::cast(h, index, Rep::I32);
        let i = Self::cast(h, i, Rep::I64);
        let reach = offset + u64::from(size);
        if !h.facts().iter().any(|k| k.0 == index && k.1 >= reach) {
            let k = Self::bits(h, Rep::I64, reach);
            self.within(h, i, [Compare::Lt, Compare::Le], |h, len| Self::binary(h, Binary::Sub, len, k))?;
            let oldest = h.facts().first().copied().filter(|_| h.facts().len() >= CHECKS);
            h.forget(|k| k.0 != index && Some(*k) != oldest);
            h.learn(Within(index, reach));
        }
        let at = Self::binary(h, Binary::Add, base, i);
        if let Ok(offset) = offset.try_into() {
            return Ok((at, offset));
        }
        let offset = Self::bits(h, Rep::I64, offset);
        Ok((Self::binary(h, Binary::Add, at, offset), 0))
    }

    fn global_get(&self, h: &mut At<'_, 'e>, d: usize, g: u32) -> R<()> {
        if let Some((_, value)) = self.cell(g) {
            h.set(d, h.get(value));
            return Ok(());
        }
        self.global_callback(h, d, g, false)?;
        self.unspill(h, self.span(g, d))
    }

    fn global_set(&self, h: &mut At<'_, 'e>, d: usize, g: u32) -> R<()> {
        let (Some((address, value)), Some(rep)) = (self.cell(g), Self::numeric(self.f, g)) else {
            self.spill(h, self.span(g, d))?;
            return self.global_callback(h, d, g, true);
        };
        let (v, p) = (Self::read(h, d, rep), h.get(address));
        // The whole word: a narrower number is zero-extended in it.
        let word = Self::cast(h, v, Rep::I64);
        Self::store_word(h, p, 0, word);
        h.set(value, v);
        for (other, cached) in self.aliases(g) {
            let same = Self::is(h, Compare::Eq, h.get(other), p);
            let new = h.push(Op::Select(same, v, h.get(cached)), rep);
            h.set(cached, new);
        }
        Ok(())
    }

    /// A jump by register `a` through the table of `w`: by comparing it with the runs of equal targets, or, when they are many for few targets, by loading
    /// its entry and comparing that. Past the table it goes on.
    fn table(&self, h: &mut At<'_, 'e>, w: Insn) -> R<Flow<Self>> {
        let (pc, cases) = (h.pc(), self.cases(w));
        let to = |o: u32| if o == u32::MAX { pc + 1 } else { Self::at(pc, o.cast_signed()) };
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (k, &o) in (0..).zip(cases.iter().chain([&u32::MAX])) {
            if runs.last().is_none_or(|x| x.1 != to(o)) {
                runs.push((k, to(o)));
            }
        }
        if matches!(runs[..], [(_, t)] if t == pc + 1) {
            return Ok(Flow::Next);
        }
        let x = Self::read(h, w.a().into(), Rep::I32);
        let entries: BTreeSet<u32> = cases.iter().copied().chain([u32::MAX]).collect();
        if runs.len() <= SEARCHED.max(2 * entries.len()) {
            return Ok(Flow::Switch(x, runs));
        }
        let len = Self::bits(h, Rep::I32, cases.len() as u64);
        let inside = Self::is(h, Compare::LtU, x, len);
        let zero = Self::bits(h, Rep::I32, 0);
        let i = h.push(Op::Select(inside, x, zero), Rep::I32);
        let i = Self::cast(h, i, Rep::I64);
        let two = Self::bits(h, Rep::I64, 2);
        let off = Self::binary(h, Binary::Shl, i, two);
        // The code owns the table and outlives the machine code made from it.
        let base = Self::bits(h, Rep::I64, cases.as_ptr() as usize as u64);
        let at = Self::binary(h, Binary::Add, base, off);
        let entry = h.push(Op::Load(Self::whole(Rep::I32), at, 0), Rep::I32);
        let past = Self::bits(h, Rep::I32, u32::MAX.into());
        let key = h.push(Op::Select(inside, entry, past), Rep::I32);
        Ok(Flow::Switch(key, entries.into_iter().map(|o| (o, to(o))).collect()))
    }

    fn returned(h: &mut At<'_, 'e>) -> Flow<Self> {
        Flow::Return(Self::bits(h, Rep::I64, WasmCtx::RETURNED))
    }
}

impl<'e> Source for WasmSource<'e> {
    type Language = Wasm;
    type Fact = Within;

    fn func(&self) {}

    fn instructions(&self) -> usize {
        self.f.code().insns.len()
    }

    fn registers(&self) -> usize {
        self.n + 3 + 2 * self.cells.len()
    }

    fn step(&self, pc: u32) -> Step {
        let w = self.insn(pc);
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let Some(op) = w.op() else { return Step::default() };
        let mut s = Step { targets: self.targets(pc), next: Self::falls(op), ..Step::default() };
        match op {
            Bc::Mov => (s.reads, s.writes) = (vec![a], vec![d]),
            Bc::Select => (s.reads, s.writes) = (vec![d, a, b], vec![d]),
            Bc::LoadInt32 | Bc::LoadInt64 | Bc::LoadBits | Bc::RefNull => s.writes.push(d),
            Bc::GlobalGet | Bc::GlobalSet => match (self.cell(w.imm32()), op == Bc::GlobalSet) {
                (Some((_, value)), false) => (s.reads, s.writes) = (vec![value], vec![d]),
                (Some((address, value)), true) => {
                    let aliases = self.aliases(w.imm32());
                    s.reads = [d, address].into_iter().chain(aliases.iter().flat_map(|x| [x.0, x.1])).collect();
                    s.writes = [value].into_iter().chain(aliases.iter().map(|x| x.1)).collect();
                }
                (None, false) => s.writes.extend(self.span(w.imm32(), d)),
                (None, true) => s.reads.extend(self.span(w.imm32(), d)),
            },
            Bc::JumpIfZero | Bc::JumpIfNonZero | Bc::BrOnNull | Bc::BrOnNonNull | Bc::JumpTable32 => s.reads.push(a),
            Bc::Jump | Bc::JumpLong | Bc::Unreachable => {}
            Bc::ReturnN => s.reads.extend(a..a + b),
            Bc::CallFunction | Bc::CallIndirect | Bc::CallRef => {
                let window = Self::window(op, w).unwrap_or_default();
                // What a handler gets below the window is there as it was when nothing is thrown.
                let kept = self.landings(pc).1.min(window.start)..window.start;
                let held: Vec<usize> = self.f.references().during(pc).filter(|&r| r < kept.start).collect();
                s.writes.extend(held.iter().copied().chain(kept.start..self.registers()));
                s.reads.extend(held.into_iter().chain(kept).chain(window));
            }
            _ => {
                if let Some((words, result)) = self.atomic(op, w) {
                    s.writes.extend(result.then_some(words.start));
                    s.reads.extend(words);
                } else if let Some((_, _, store, _)) = self.access(op, w) {
                    s.reads.extend([a, self.mem_base(), self.mem_len()]);
                    if self.f.shared {
                        s.writes.push(self.mem_len());
                    }
                    if store { s.reads.push(d) } else { s.writes.push(d) }
                } else if let Some(t) = self.touched(op, w) {
                    (s.reads, s.writes) = (t.reads, t.writes);
                    if t.memory {
                        s.reads.extend([self.mem_base(), self.mem_len()]);
                        if self.f.shared {
                            s.writes.push(self.mem_len());
                        }
                    }
                } else if scalar(op).is_some() {
                    let [_, q, r] = op.spec().args();
                    s.reads.extend([(q, a), (r, b)].into_iter().filter(|x| x.0 == Arg::Reg).map(|x| x.1));
                    s.writes.push(d);
                } else {
                    // The interpreter runs it: it may read any register, and write it.
                    s.reads.extend(0..self.n);
                    s.writes.extend(0..self.registers());
                }
            }
        }
        s
    }

    /// A call has the parameter words in `io`, the first of them also in registers.
    fn enter(&self, h: &mut At<'_, 'e>) -> R<()> {
        for r in (0..self.n).filter(|&r| h.is_live(r)).collect::<Vec<_>>() {
            let v = if !self.looped && r < (self.f.params as usize).min(WasmCtx::PARAMS) {
                h.push(Op::Param(u32::try_from(2 + r).expect("a few")), Rep::Word)
            } else if self.looped || r < self.f.params as usize {
                let io = Self::io(h);
                Self::load_word(h, io, Self::word_at(r)?)
            } else {
                Self::bits(h, Rep::Word, 0)
            };
            h.set(r, v);
        }
        self.reload(h, true)
    }

    fn enter_inlined(&self, _: &mut At<'_, 'e>, _: &[V]) -> R<()> {
        Err("no call is gone into".into())
    }

    /// `WasmCtx::osr` names the loop.
    fn is_entered(&self, h: &mut At<'_, 'e>) -> R<V> {
        let (resume, me) = (Self::context(h, WasmCtx::OSR), Self::bits(h, Rep::I64, h.pc().into()));
        Ok(Self::is(h, Compare::Eq, resume, me))
    }

    fn price(&self, _: u32) -> u32 {
        1
    }

    fn toll(&self) -> u32 {
        0
    }

    /// Asks the runtime when the budget is spent, which stops for another thread. What answers may do anything, so the registers that are not the
    /// function's own are defined again on that way.
    fn poll(&self, h: &mut At<'_, 'e>) -> R<()> {
        let (none, left) = (Self::bits(h, Rep::I64, 0), h.push(Op::Budget, Rep::I64));
        let some = Self::is(h, Compare::Lt, none, left);
        h.unless(some, |h| {
            let s = Self::callback(h, self.f.poll, &[]);
            Self::check(h, s)?;
            self.reload(h, true)
        })
    }

    fn stop(&self, h: &mut At<'_, 'e>, why: u64) -> R<V> {
        let cx = Self::ctx(h);
        let status = Self::bits(h, Rep::I64, WasmCtx::TRAPPED);
        let why = Self::bits(h, Rep::I64, why);
        Self::store_word(h, cx, WasmCtx::TRAP, why);
        Self::store_word(h, cx, WasmCtx::STATUS, status);
        Ok(status)
    }

    fn translate(&self, h: &mut At<'_, 'e>) -> R<Flow<Self>> {
        let (pc, w) = (h.pc(), self.insn(h.pc()));
        let op = w.op().ok_or("no instruction")?;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let target = Self::at(pc, w.off().into());
        match op {
            Bc::Mov => h.set(d, h.get(a)),
            Bc::LoadInt32 => {
                let v = Self::bits(h, Rep::I32, w.imm32().into());
                h.set(d, v);
            }
            Bc::LoadInt64 => {
                let v = Self::bits(h, Rep::I64, i64::from(w.imm32().cast_signed()).cast_unsigned());
                h.set(d, v);
            }
            Bc::LoadBits => {
                let Some(&Constant::Bits(bits)) = self.f.code().constants.get(w.imm32() as usize) else { return Err("no constant".into()) };
                let v = Self::bits(h, Rep::Word, bits);
                h.set(d, v);
            }
            Bc::RefNull => {
                let v = Self::bits(h, Rep::I64, 0);
                h.set(d, v);
            }
            Bc::Select => {
                let c = Self::flag(h, d);
                let (x, y) = (h.get(a), h.get(b));
                let rep = self.join(Self::rep(h, x), Self::rep(h, y)).ok_or("no type")?;
                let (x, y) = (Self::cast(h, x, rep), Self::cast(h, y, rep));
                let v = h.push(Op::Select(c, x, y), rep);
                h.set(d, v);
            }
            Bc::Jump => return Ok(Flow::Jump(target)),
            Bc::JumpLong => return Ok(Flow::Jump(Self::at(pc, w.imm32().cast_signed()))),
            Bc::JumpIfNonZero => return Ok(Flow::Branch(Self::flag(h, a), target, pc + 1)),
            Bc::JumpIfZero => return Ok(Flow::Branch(Self::flag(h, a), pc + 1, target)),
            Bc::BrOnNull | Bc::BrOnNonNull => {
                let v = Self::read(h, a, Rep::I64);
                let there = Self::is_not_zero(h, v);
                return Ok(if op == Bc::BrOnNull { Flow::Branch(there, pc + 1, target) } else { Flow::Branch(there, target, pc + 1) });
            }
            Bc::JumpTable32 => return self.table(h, w),
            Bc::ReturnN => {
                let io = Self::io(h);
                for i in 0..b {
                    let v = Self::read(h, a + i, Rep::I64);
                    Self::store_word(h, io, Self::word_at(i)?, v);
                }
                return Ok(Self::returned(h));
            }
            Bc::Unreachable => {
                h.stop(0)?;
                return Ok(Flow::End);
            }
            Bc::GlobalGet => self.global_get(h, d, w.imm32())?,
            Bc::GlobalSet => self.global_set(h, d, w.imm32())?,
            Bc::CallFunction | Bc::CallIndirect | Bc::CallRef => return self.call(h, op, w),
            Bc::ThrowTag | Bc::ThrowRef => return self.throw(h),
            Bc::ReturnCall | Bc::ReturnCallIndirect | Bc::ReturnCallRef => {
                self.step_out(h)?;
                let io = Self::io(h);
                for i in 0..self.f.results as usize {
                    let p = self.file(h, i)?;
                    let v = Self::load_word(h, p, 0);
                    Self::store_word(h, io, Self::word_at(i)?, v);
                }
                return Ok(Self::returned(h));
            }
            _ => {
                if let Some((words, result)) = self.atomic(op, w) {
                    self.spill(h, words.clone())?;
                    self.interpret(h)?;
                    self.unspill(h, words.take(result.into()))?;
                } else if let Some((access, rep, store, offset)) = self.access(op, w) {
                    let v = store.then(|| Self::read(h, d, rep));
                    let (p, off) = self.address(h, a, offset, access.bytes)?;
                    if let Some(v) = v {
                        h.push(Op::Store(access, p, off, v), Rep::None);
                    } else {
                        let v = h.push(Op::Load(access, p, off), rep);
                        h.set(d, v);
                    }
                } else if let Some(what) = scalar(op) {
                    let [_, q, r] = op.spec().args();
                    if q != Arg::Reg {
                        return Err(format!("{op:?} of no register"));
                    }
                    let x = Self::read(h, a, what.0);
                    let y = (r == Arg::Reg).then(|| Self::read(h, b, what.0));
                    let v = Self::compute(h, what, x, y)?;
                    Self::put(h, d, v);
                } else if op.spec().fmt() == Fmt::B {
                    return Err(format!("{op:?} is not machine code"));
                } else if !self.vector(h, op, w)? {
                    self.step_out(h)?;
                    if !Self::falls(op) {
                        return Ok(Flow::Return(Self::context(h, WasmCtx::STATUS)));
                    }
                }
            }
        }
        Ok(Flow::Next)
    }

    fn join(&self, a: Rep, b: Rep) -> Option<Rep> {
        Some(match (a, b) {
            _ if a == b => a,
            (Rep::Word, x) | (x, Rep::Word) => x,
            _ => Rep::I64,
        })
    }

    fn convert(&self, h: &mut At<'_, 'e>, v: V, to: Rep) -> R<V> {
        Ok(Self::cast(h, v, to))
    }
}
