//! The WebAssembly tier: a whole function at a time, through mliruno (`native.rs`).
//!
//! A function's instructions become `llvm.func @wasm(%ctx: i64, %io: i64, %p0 .. %p5: i64) -> i64`, whose result is
//! the `WasmCtx` status: the parameter words are in `io`, the first `WasmCtx::PARAMS` also in `%p…`. Every register is a set of `llvm.alloca`s, one per type it is used at (i32, i64, f32, f64);
//! a forward dataflow over the instructions tells, at each point, which of them holds the register (or that it is a
//! constant), so reading converts at most once and mem2reg turns the slots into typed SSA values. Memory 0's base and
//! length, and the address and value of each number global it uses, are more slots, reloaded after any callback
//! (which may grow the memory, set a global or let the collector move the globals); a `global.set` also writes the
//! word through. A memory access is checked against the length once per
//! register value and block: the memory never shrinks.
//!
//! What it does not compile itself it hands to the executor's callbacks (`WasmJitFunction`), over a register file in
//! its frame: `step` runs one instruction in the interpreter (SIMD, GC, tables, bulk memory, exceptions),
//! `call` / `indirect` / `call_ref` a call, `global` a reference or `v128` global. Every scalar operation is machine
//! code: the intrinsics A64 has instructions for are selected by the rules in `native/a64.rs`.
//! A call to a function of the same module that has machine code goes straight to it, the first parameters in
//! registers, while the native stack is above `WasmCtx::limit`.
//!
//! A function with loops also gets `@osr`, the same body entered at the loop header `WasmCtx::osr` names with every
//! register in `io`.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op, WasmValType};
use j8executor::{WasmCtx, WasmJitFunction, WasmMachine, WasmTier};
use j8lockfree::{AtomicRefCell, OnceBox};

use j8codegen::Arena;
use j8codegen::NativeBackend;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ty {
    I32,
    I64,
    F32,
    F64,
}

impl Ty {
    fn llvm(self) -> &'static str {
        match self {
            Ty::I32 => "i32",
            Ty::I64 => "i64",
            Ty::F32 => "f32",
            Ty::F64 => "f64",
        }
    }

    /// The integer type of the same width.
    fn int(self) -> Ty {
        match self {
            Ty::I32 | Ty::F32 => Ty::I32,
            Ty::I64 | Ty::F64 => Ty::I64,
        }
    }
}

/// What a register holds at a point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Nothing anyone reads.
    Unset,
    /// These bits (the interpreter's word).
    Const(u64),
    /// The value in its `ty` slot.
    Is(Ty),
}

impl State {
    fn join(self, o: State) -> State {
        match (self, o) {
            (State::Unset, x) | (x, State::Unset) => x,
            (a, b) if a == b => a,
            (State::Const(_), State::Is(t)) | (State::Is(t), State::Const(_)) => State::Is(t),
            _ => State::Is(Ty::I64),
        }
    }
}

/// What an instruction does to the registers, for the dataflow and the emitter alike.
enum Effect {
    None,
    /// `d` becomes a value of this type.
    Def(u16, Ty),
    Const(u16, u64),
    Copy(u16, u16),
    /// `d = d ? a : b`.
    Select(u16, u16, u16),
    /// These registers come back from the register file as words.
    Reload(Vec<u16>),
}

/// The registers an instruction reads and writes.
#[derive(Default)]
struct UseDef {
    uses: Vec<usize>,
    defs: Vec<usize>,
}

struct Bits(Vec<u64>);

impl Bits {
    fn new(n: usize) -> Self {
        Bits(vec![0; n.div_ceil(64).max(1)])
    }

    fn get(&self, i: usize) -> bool {
        self.0.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
    }

    fn set(&mut self, i: usize, on: bool) {
        if let Some(w) = self.0.get_mut(i / 64) {
            if on {
                *w |= 1 << (i % 64);
            } else {
                *w &= !(1 << (i % 64));
            }
        }
    }
}

impl Clone for Bits {
    fn clone(&self) -> Self {
        Bits(self.0.clone())
    }
}

impl PartialEq for Bits {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
}

/// Where an instruction goes besides the next one.
fn targets(f: &WasmJitFunction<'_>, pc: usize) -> Vec<usize> {
    let w = f.code.insns[pc];
    let at = |off: i64| usize::try_from(i64::try_from(pc).unwrap_or(0) + off).unwrap_or(usize::MAX);
    match w.op() {
        Some(Op::Jump | Op::JumpIfZero | Op::JumpIfNonZero | Op::BrOnNull | Op::BrOnNonNull | Op::BrOnCast | Op::BrOnCastFail) => vec![at(i64::from(w.off()))],
        Some(Op::JumpLong) => vec![at(i64::from(w.imm32().cast_signed()))],
        Some(Op::JumpTable32) => match f.code.constants.get(usize::from(w.b())) {
            Some(Constant::JumpTable(t)) => t.iter().filter(|&&o| o != u32::MAX).map(|&o| at(i64::from(o))).collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn falls(op: Op) -> bool {
    !matches!(op, Op::Jump | Op::JumpLong | Op::ReturnN | Op::ReturnCall | Op::ReturnCallIndirect | Op::ReturnCallRef | Op::Unreachable | Op::ThrowTag | Op::ThrowRef)
}

/// The scalar operations machine code computes itself, and the type of their result.
fn native(op: Op) -> Option<Ty> {
    use Op as O;
    Some(match op {
        O::Add32 | O::Sub32 | O::Mul32 | O::And32 | O::Or32 | O::Xor32 | O::Shl32 | O::Sar32 | O::Shr32 | O::Rotl | O::Rotr | O::DivS | O::DivU | O::RemS | O::RemU => Ty::I32,
        O::Seq32 | O::Sne32 | O::Slt32 | O::SltU | O::Sgt32 | O::SgtU | O::Sle32 | O::SleU | O::Sge32 | O::SgeU | O::Eqz => Ty::I32,
        O::Seq64 | O::Sne64 | O::Slt64 | O::SltU64 | O::Sgt64 | O::SgtU64 | O::Sle64 | O::SleU64 | O::Sge64 | O::SgeU64 | O::Eqz64 | O::RefEq | O::RefIsNull => Ty::I32,
        O::Add64 | O::Sub64 | O::Mul64 | O::And64 | O::Or64 | O::Xor64 | O::Shl64 | O::Sar64 | O::Shr64 | O::Rotl64 | O::Rotr64 | O::DivS64 | O::DivU64 | O::RemS64 | O::RemU64 => Ty::I64,
        O::Sext8 | O::Sext16 | O::WrapI64 => Ty::I32,
        O::Sext8To64 | O::Sext16To64 | O::Sext32To64 | O::ExtendI32S | O::ExtendI32U => Ty::I64,
        O::FAdd | O::FSub | O::FMul | O::FDiv | O::FNeg | O::FAbs | O::FCopySign => Ty::F64,
        O::F32Add | O::F32Sub | O::F32Mul | O::F32Div | O::F32Neg | O::F32Abs | O::F32CopySign => Ty::F32,
        O::FEq | O::FNe | O::FLt | O::FGt | O::FLe | O::FGe | O::F32Eq | O::F32Ne | O::F32Lt | O::F32Gt | O::F32Le | O::F32Ge => Ty::I32,
        O::F32SConvertI32 | O::F32UConvertI32 | O::F32SConvertI64 | O::F32UConvertI64 | O::F32ConvertF64 | O::F32ReinterpretI32 => Ty::F32,
        O::F64SConvertI32 | O::F64UConvertI32 | O::F64SConvertI64 | O::F64UConvertI64 | O::F64ConvertF32 | O::F64ReinterpretI64 => Ty::F64,
        O::I32ReinterpretF32 => Ty::I32,
        O::I64ReinterpretF64 | O::RefAsNonNull => Ty::I64,
        O::I32Load | O::I32Load8S | O::I32Load8U | O::I32Load16S | O::I32Load16U => Ty::I32,
        O::I64Load | O::I64Load8S | O::I64Load8U | O::I64Load16S | O::I64Load16U | O::I64Load32S | O::I64Load32U => Ty::I64,
        O::F32Load => Ty::F32,
        O::F64Load => Ty::F64,
        O::Clz | O::Ctz | O::Popcnt => Ty::I32,
        O::Clz64 | O::Ctz64 | O::Popcnt64 => Ty::I64,
        O::FMin | O::FMax | O::FSqrt | O::FCeil | O::FFloor | O::FTrunc | O::FNearest => Ty::F64,
        O::F32Min | O::F32Max | O::F32Sqrt | O::F32Ceil | O::F32Floor | O::F32Trunc | O::F32Nearest => Ty::F32,
        O::I32SConvertF32 | O::I32UConvertF32 | O::I32SConvertF64 | O::I32UConvertF64 | O::I32SConvertSatF32 | O::I32UConvertSatF32 | O::I32SConvertSatF64 | O::I32UConvertSatF64 => Ty::I32,
        O::I64SConvertF32 | O::I64UConvertF32 | O::I64SConvertF64 | O::I64UConvertF64 | O::I64SConvertSatF32 | O::I64UConvertSatF32 | O::I64SConvertSatF64 | O::I64UConvertSatF64 => Ty::I64,
        _ => return None,
    })
}

/// The type a scalar operation reads its operands at.
fn operand(op: Op) -> Ty {
    use Op as O;
    match op {
        O::Add64 | O::Sub64 | O::Mul64 | O::And64 | O::Or64 | O::Xor64 | O::Shl64 | O::Sar64 | O::Shr64 | O::Rotl64 | O::Rotr64 | O::DivS64 | O::DivU64 | O::RemS64 | O::RemU64 => Ty::I64,
        O::Seq64 | O::Sne64 | O::Slt64 | O::SltU64 | O::Sgt64 | O::SgtU64 | O::Sle64 | O::SleU64 | O::Sge64 | O::SgeU64 | O::Eqz64 | O::RefEq | O::RefIsNull | O::RefAsNonNull => Ty::I64,
        O::Clz64 | O::Ctz64 | O::Popcnt64 | O::Sext8To64 | O::Sext16To64 | O::Sext32To64 | O::WrapI64 => Ty::I64,
        O::F32SConvertI64 | O::F32UConvertI64 | O::F64SConvertI64 | O::F64UConvertI64 | O::F64ReinterpretI64 => Ty::I64,
        O::FAdd | O::FSub | O::FMul | O::FDiv | O::FNeg | O::FAbs | O::FCopySign | O::FMin | O::FMax | O::FSqrt | O::FCeil | O::FFloor | O::FTrunc | O::FNearest => Ty::F64,
        O::FEq | O::FNe | O::FLt | O::FGt | O::FLe | O::FGe | O::F32ConvertF64 | O::I64ReinterpretF64 => Ty::F64,
        O::I32SConvertF64 | O::I32UConvertF64 | O::I64SConvertF64 | O::I64UConvertF64 | O::I32SConvertSatF64 | O::I32UConvertSatF64 | O::I64SConvertSatF64 | O::I64UConvertSatF64 => Ty::F64,
        O::F32Add | O::F32Sub | O::F32Mul | O::F32Div | O::F32Neg | O::F32Abs | O::F32CopySign | O::F32Min | O::F32Max | O::F32Sqrt | O::F32Ceil | O::F32Floor | O::F32Trunc | O::F32Nearest => Ty::F32,
        O::F32Eq | O::F32Ne | O::F32Lt | O::F32Gt | O::F32Le | O::F32Ge | O::F64ConvertF32 | O::I32ReinterpretF32 => Ty::F32,
        O::I32SConvertF32 | O::I32UConvertF32 | O::I64SConvertF32 | O::I64UConvertF32 | O::I32SConvertSatF32 | O::I32UConvertSatF32 | O::I64SConvertSatF32 | O::I64UConvertSatF32 => Ty::F32,
        _ => Ty::I32,
    }
}

/// Memory accesses: `(type in memory, bytes, signed extension, result)`; `None` for a store's.
fn load(op: Op) -> Option<(&'static str, u64, Option<bool>, Ty)> {
    use Op as O;
    Some(match op {
        O::I32Load => ("i32", 4, None, Ty::I32),
        O::I64Load => ("i64", 8, None, Ty::I64),
        O::F32Load => ("f32", 4, None, Ty::F32),
        O::F64Load => ("f64", 8, None, Ty::F64),
        O::I32Load8S => ("i8", 1, Some(true), Ty::I32),
        O::I32Load8U => ("i8", 1, Some(false), Ty::I32),
        O::I32Load16S => ("i16", 2, Some(true), Ty::I32),
        O::I32Load16U => ("i16", 2, Some(false), Ty::I32),
        O::I64Load8S => ("i8", 1, Some(true), Ty::I64),
        O::I64Load8U => ("i8", 1, Some(false), Ty::I64),
        O::I64Load16S => ("i16", 2, Some(true), Ty::I64),
        O::I64Load16U => ("i16", 2, Some(false), Ty::I64),
        O::I64Load32S => ("i32", 4, Some(true), Ty::I64),
        O::I64Load32U => ("i32", 4, Some(false), Ty::I64),
        _ => return None,
    })
}

/// Stores: `(type in memory, bytes, the type the value is read at)`.
fn store(op: Op) -> Option<(&'static str, u64, Ty)> {
    use Op as O;
    Some(match op {
        O::I32Store => ("i32", 4, Ty::I32),
        O::I64Store => ("i64", 8, Ty::I64),
        O::F32Store => ("f32", 4, Ty::F32),
        O::F64Store => ("f64", 8, Ty::F64),
        O::I32Store8 => ("i8", 1, Ty::I32),
        O::I32Store16 => ("i16", 2, Ty::I32),
        O::I64Store8 => ("i8", 1, Ty::I64),
        O::I64Store16 => ("i16", 2, Ty::I64),
        O::I64Store32 => ("i32", 4, Ty::I64),
        _ => return None,
    })
}

/// Why compilation gave up.
#[derive(Debug)]
struct Refused(String);

type Lowering<T> = Result<T, Refused>;

/// The callbacks a compiled function calls, by address.
struct Callbacks {
    step: u64,
    call: u64,
    global: u64,
    indirect: u64,
    call_ref: u64,
}

/// One function's translation to the llvm dialect.
struct Lower<'f> {
    f: &'f WasmJitFunction<'f>,
    n: usize,
    cb: Callbacks,
    /// Whether each instruction starts a block.
    start: Vec<bool>,
    /// The registers live before each instruction.
    live: Vec<Bits>,
    /// Each block's entry state (by start pc), once something reaches it.
    entry: Vec<Option<Vec<State>>>,
    /// Loop headers: where OSR enters.
    headers: Vec<usize>,
    /// The slots used.
    slots: BTreeSet<(usize, Ty)>,
    out: String,
    vals: u32,
    labels: u32,
    /// The trap blocks used, by trap code.
    traps: BTreeSet<u64>,
    st: Vec<State>,
    /// The integer constants among the values made so far (their bits, masked to their width).
    known: BTreeMap<String, u64>,
    /// In the block being emitted: the `i1` a register's 0 / 1 came from, while it still holds it.
    conds: Vec<Option<String>>,
    /// The `i1` behind the result of the comparison just computed.
    pending: Option<String>,
    /// In the block being emitted: how far past each register's value memory 0 is known to reach.
    checked: Vec<(u16, u64)>,
    /// The number globals the function uses: their addresses are slots.
    cells: BTreeSet<u32>,
}

impl<'f> Lower<'f> {
    const MEM_BASE: &'static str = "%mb";
    const MEM_LEN: &'static str = "%ml";

    fn new(f: &'f WasmJitFunction<'f>) -> Lowering<Self> {
        let insns = &f.code.insns;
        let n = usize::try_from(f.registers).unwrap_or(0).max(usize::try_from(f.params).unwrap_or(0));
        if insns.is_empty() {
            return Err(Refused("no instructions".into()));
        }
        let mut start = vec![false; insns.len() + 1];
        start[0] = true;
        let mut headers = Vec::new();
        for pc in 0..insns.len() {
            let Some(op) = insns[pc].op() else { return Err(Refused(format!("pc {pc}: not an instruction"))) };
            let ts = targets(f, pc);
            if !ts.is_empty() || !falls(op) || op == Op::JumpTable32 {
                start[pc + 1] = true;
            }
            for t in ts {
                if t >= insns.len() {
                    return Err(Refused(format!("pc {pc}: branch out of the function")));
                }
                start[t] = true;
                if t <= pc && matches!(op, Op::Jump | Op::JumpLong | Op::JumpIfZero | Op::JumpIfNonZero) {
                    headers.push(t);
                }
            }
        }
        headers.sort_unstable();
        headers.dedup();
        let cb = Callbacks { step: f.step, call: f.call, global: f.global, indirect: f.indirect, call_ref: f.call_ref };
        let mut me = Lower {
            f,
            n,
            cb,
            start,
            live: Vec::new(),
            entry: vec![None; insns.len() + 1],
            headers,
            slots: BTreeSet::new(),
            out: String::new(),
            vals: 0,
            labels: 0,
            traps: BTreeSet::new(),
            st: Vec::new(),
            known: BTreeMap::new(),
            conds: vec![None; n],
            pending: None,
            checked: Vec::new(),
            cells: BTreeSet::new(),
        };
        me.cells = insns.iter().filter(|w| matches!(w.op(), Some(Op::GlobalGet | Op::GlobalSet)) && me.numeric(w.imm32()).is_some()).map(|w| w.imm32()).collect();
        me.liveness();
        me.dataflow()?;
        Ok(me)
    }

    fn insn(&self, pc: usize) -> Insn {
        self.f.code.insns[pc]
    }

    /// The type of global `g` when it is a number, whose word machine code reaches in place.
    fn numeric(&self, g: u32) -> Option<Ty> {
        match self.f.globals.get(usize::try_from(g).ok()?)? {
            WasmValType::I32 => Some(Ty::I32),
            WasmValType::I64 => Some(Ty::I64),
            WasmValType::F32 => Some(Ty::F32),
            WasmValType::F64 => Some(Ty::F64),
            WasmValType::V128 | WasmValType::Ref(_) => None,
        }
    }

    /// The slot holding the address of number global `g`.
    fn cell(g: u32) -> String {
        format!("%g{g}")
    }

    /// The slot holding the value of number global `g`, which its word in memory is kept equal to.
    fn cached(g: u32) -> String {
        format!("%gv{g}")
    }

    /// Calls and `step`: the registers they read from the register file, `(from, to)`.
    fn window(&self, op: Op, w: Insn) -> Option<(usize, usize)> {
        let (a, b) = (usize::from(w.a()), usize::from(w.b()));
        match op {
            Op::CallFunction | Op::ReturnCall => Some((b, b + a)),
            Op::CallIndirect | Op::CallRef | Op::ReturnCallIndirect | Op::ReturnCallRef => Some((b, b + a + 1)),
            _ => None,
        }
    }

    /// Whether `op` is compiled to a `step` of the interpreter.
    fn stepped(&self, op: Op) -> bool {
        let computed = native(op).is_some() && load(op).is_none();
        !computed
            && !self.direct_memory(op)
            && !matches!(
                op,
                Op::Mov
                    | Op::LoadInt32
                    | Op::LoadInt64
                    | Op::LoadBits
                    | Op::RefNull
                    | Op::Select
                    | Op::GlobalGet
                    | Op::GlobalSet
                    | Op::Jump
                    | Op::JumpLong
                    | Op::JumpIfZero
                    | Op::JumpIfNonZero
                    | Op::BrOnNull
                    | Op::BrOnNonNull
                    | Op::JumpTable32
                    | Op::ReturnN
                    | Op::Unreachable
                    | Op::CallFunction
                    | Op::CallIndirect
                    | Op::CallRef
            )
    }

    /// Whether `op` is a memory access machine code does itself (memory 0, a known index width).
    fn direct_memory(&self, op: Op) -> bool {
        self.f.memory64.is_some() && (load(op).is_some() || store(op).is_some())
    }

    fn use_def(&self, pc: usize) -> UseDef {
        let w = self.insn(pc);
        let Some(op) = w.op() else { return UseDef::default() };
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let mut u = UseDef::default();
        let all = |u: &mut UseDef| u.uses.extend(0..self.n);
        match op {
            Op::Mov => {
                u.uses.push(a);
                u.defs.push(d);
            }
            Op::Select => {
                u.uses.extend([d, a, b]);
                u.defs.push(d);
            }
            Op::LoadInt32 | Op::LoadInt64 | Op::LoadBits | Op::RefNull => u.defs.push(d),
            Op::GlobalGet if self.numeric(w.imm32()).is_some() => u.defs.push(d),
            Op::GlobalSet if self.numeric(w.imm32()).is_some() => u.uses.push(d),
            Op::GlobalGet => {}
            Op::GlobalSet => u.uses.extend([d, d + 1]),
            Op::JumpIfZero | Op::JumpIfNonZero | Op::BrOnNull | Op::BrOnNonNull | Op::JumpTable32 => u.uses.push(a),
            Op::Jump | Op::JumpLong | Op::Unreachable => {}
            Op::ReturnN => u.uses.extend(a..a + b),
            Op::CallFunction | Op::CallIndirect | Op::CallRef => {
                if let Some((from, to)) = self.window(op, w) {
                    u.uses.extend(from..to);
                }
            }
            _ if self.direct_memory(op) => {
                u.uses.push(a);
                if store(op).is_some() {
                    u.uses.push(d);
                } else {
                    u.defs.push(d);
                }
            }
            _ if native(op).is_some() => {
                let [_, q, r] = op.spec().args();
                if q == Arg::Reg {
                    u.uses.push(a);
                }
                if r == Arg::Reg {
                    u.uses.push(b);
                }
                u.defs.push(d);
            }
            _ => all(&mut u),
        }
        u.uses.retain(|&x| x < self.n);
        u.defs.retain(|&x| x < self.n);
        u
    }

    fn liveness(&mut self) {
        let len = self.f.code.insns.len();
        let ud: Vec<UseDef> = (0..len).map(|pc| self.use_def(pc)).collect();
        let succs: Vec<Vec<usize>> = (0..len).map(|pc| targets(self.f, pc)).collect();
        let mut live = vec![Bits::new(self.n); len + 1];
        let mut changed = true;
        while changed {
            changed = false;
            for pc in (0..len).rev() {
                let mut out = Bits::new(self.n);
                let op = self.insn(pc).op();
                let union = |out: &mut Bits, b: &Bits| {
                    for (x, y) in out.0.iter_mut().zip(&b.0) {
                        *x |= *y;
                    }
                };
                if op.is_some_and(falls) {
                    union(&mut out, &live[pc + 1]);
                }
                for &t in &succs[pc] {
                    union(&mut out, &live[t]);
                }
                for &x in &ud[pc].defs {
                    out.set(x, false);
                }
                for &x in &ud[pc].uses {
                    out.set(x, true);
                }
                if out != live[pc] {
                    live[pc] = out;
                    changed = true;
                }
            }
        }
        self.live = live;
    }

    fn effect(&self, pc: usize) -> Effect {
        let w = self.insn(pc);
        let Some(op) = w.op() else { return Effect::None };
        let (d, a, b) = (w.d(), w.a(), w.b());
        let live_after = |r: usize| self.live.get(pc + 1).is_some_and(|l| l.get(r));
        match op {
            Op::Mov => Effect::Copy(d, a),
            Op::Select => Effect::Select(d, a, b),
            Op::LoadInt32 | Op::RefNull => Effect::Const(d, if op == Op::RefNull { 0 } else { u64::from(w.imm32()) }),
            Op::LoadInt64 => Effect::Const(d, i64::from(w.imm32().cast_signed()).cast_unsigned()),
            Op::LoadBits => match self.f.code.constants.get(usize::try_from(w.imm32()).unwrap_or(usize::MAX)) {
                Some(&Constant::Bits(v)) => Effect::Const(d, v),
                _ => Effect::Reload(vec![d]),
            },
            Op::GlobalGet => match self.numeric(w.imm32()) {
                Some(t) => Effect::Def(d, t),
                None => Effect::Reload(vec![d, d + 1]),
            },
            Op::CallFunction | Op::CallIndirect | Op::CallRef => {
                let from = usize::from(b);
                Effect::Reload((from..self.n).filter(|&r| live_after(r)).filter_map(|r| u16::try_from(r).ok()).collect())
            }
            _ if self.direct_memory(op) && store(op).is_some() => Effect::None,
            _ if self.direct_memory(op) => Effect::Def(d, load(op).map_or(Ty::I64, |l| l.3)),
            _ => match native(op) {
                Some(t) if load(op).is_none() => Effect::Def(d, t),
                _ if self.stepped(op) => Effect::Reload((0..self.n).filter(|&r| live_after(r)).filter_map(|r| u16::try_from(r).ok()).collect()),
                _ => Effect::None,
            },
        }
    }

    fn apply(&self, e: &Effect, st: &mut [State]) {
        let at = |r: u16| usize::from(r);
        match *e {
            Effect::None => {}
            Effect::Def(d, t) => {
                if let Some(s) = st.get_mut(at(d)) {
                    *s = State::Is(t);
                }
            }
            Effect::Const(d, k) => {
                if let Some(s) = st.get_mut(at(d)) {
                    *s = State::Const(k);
                }
            }
            Effect::Copy(d, a) => {
                let v = st.get(at(a)).copied().unwrap_or(State::Unset);
                if let Some(s) = st.get_mut(at(d)) {
                    *s = v;
                }
            }
            Effect::Select(d, a, b) => {
                let (x, y) = (st.get(at(a)).copied().unwrap_or(State::Unset), st.get(at(b)).copied().unwrap_or(State::Unset));
                let v = match (x, y) {
                    (State::Is(p), State::Is(q)) if p == q => State::Is(p),
                    (State::Is(p), State::Const(_)) | (State::Const(_), State::Is(p)) => State::Is(p),
                    _ => State::Is(Ty::I64),
                };
                if let Some(s) = st.get_mut(at(d)) {
                    *s = v;
                }
            }
            Effect::Reload(ref rs) => {
                for &r in rs {
                    if let Some(s) = st.get_mut(at(r)) {
                        *s = State::Is(Ty::I64);
                    }
                }
            }
        }
    }

    /// The state entering `t` from a state `st`: only the registers live there.
    fn narrow(&self, t: usize, st: &[State]) -> Vec<State> {
        st.iter().enumerate().map(|(r, &s)| if self.live[t].get(r) { s } else { State::Unset }).collect()
    }

    /// The type parameter `r` is read at most: it is converted to that once, on entry.
    fn preferred(&self, r: usize) -> Ty {
        let mut votes = [0usize; 4];
        let mut vote = |x: u16, t: Ty| {
            if usize::from(x) == r {
                votes[t as usize] += 1;
            }
        };
        let index = if self.f.memory64 == Some(true) { Ty::I64 } else { Ty::I32 };
        for &w in &self.f.code.insns {
            let Some(op) = w.op() else { continue };
            match op {
                Op::JumpIfZero | Op::JumpIfNonZero | Op::JumpTable32 => vote(w.a(), Ty::I32),
                Op::Select => vote(w.d(), Ty::I32),
                Op::GlobalSet => {
                    if let Some(t) = self.numeric(w.imm32()) {
                        vote(w.d(), t);
                    }
                }
                _ if self.direct_memory(op) => {
                    vote(w.a(), index);
                    if let Some((_, _, t)) = store(op) {
                        vote(w.d(), t);
                    }
                }
                _ if native(op).is_some() => {
                    let [_, q, rr] = op.spec().args();
                    if q == Arg::Reg {
                        vote(w.a(), operand(op));
                    }
                    if rr == Arg::Reg {
                        vote(w.b(), operand(op));
                    }
                }
                _ => {}
            }
        }
        let best = (0..4).max_by_key(|&i| (votes[i], i == Ty::I64 as usize)).unwrap_or(1);
        if votes[best] == 0 { Ty::I64 } else { [Ty::I32, Ty::I64, Ty::F32, Ty::F64][best] }
    }

    fn dataflow(&mut self) -> Lowering<()> {
        let len = self.f.code.insns.len();
        let params = usize::try_from(self.f.params).unwrap_or(0);
        let first: Vec<State> = (0..self.n).map(|r| if r < params { State::Is(self.preferred(r)) } else { State::Const(0) }).collect();
        self.entry[0] = Some(self.narrow(0, &first));
        let mut work: BTreeSet<usize> = BTreeSet::from([0]);
        let mut rounds = 0usize;
        while let Some(s) = work.pop_first() {
            rounds += 1;
            if rounds > 64 * (len + 1) {
                return Err(Refused("the register types do not settle".into()));
            }
            let mut st = self.entry[s].clone().unwrap_or_default();
            let mut pc = s;
            loop {
                let e = self.effect(pc);
                self.apply(&e, &mut st);
                let op = self.insn(pc).op();
                let mut next: Vec<usize> = targets(self.f, pc);
                if op.is_some_and(falls) && pc + 1 < len {
                    next.push(pc + 1);
                }
                let ends = pc + 1 >= len || self.start[pc + 1] || !op.is_some_and(falls) || !targets(self.f, pc).is_empty();
                if ends {
                    for t in next {
                        let inc = self.narrow(t, &st);
                        let merged = match &self.entry[t] {
                            None => inc,
                            Some(old) => old.iter().zip(&inc).map(|(a, b)| a.join(*b)).collect(),
                        };
                        if self.entry[t].as_ref() != Some(&merged) {
                            self.entry[t] = Some(merged);
                            work.insert(t);
                        }
                    }
                    break;
                }
                pc += 1;
            }
        }
        Ok(())
    }

    // ---- emission ----

    fn val(&mut self, text: &str) -> String {
        self.vals += 1;
        let v = format!("%v{}", self.vals);
        let _ = writeln!(self.out, "    {v} = {text}");
        v
    }

    fn stmt(&mut self, text: &str) {
        let _ = writeln!(self.out, "    {text}");
    }

    fn label(&mut self) -> String {
        self.labels += 1;
        format!("^x{}", self.labels)
    }

    fn block(&mut self, l: &str) {
        let _ = writeln!(self.out, "  {l}:");
    }

    fn k(&mut self, ty: Ty, bits: u64) -> String {
        match ty {
            Ty::I32 => {
                let v = self.val(&format!("llvm.mlir.constant({} : i32) : i32", (bits as u32).cast_signed()));
                self.known.insert(v.clone(), bits & 0xFFFF_FFFF);
                v
            }
            Ty::I64 => {
                let v = self.val(&format!("llvm.mlir.constant({} : i64) : i64", bits.cast_signed()));
                self.known.insert(v.clone(), bits);
                v
            }
            Ty::F32 | Ty::F64 => {
                let i = self.k(ty.int(), bits);
                self.val(&format!("llvm.bitcast {i} : {} to {}", ty.int().llvm(), ty.llvm()))
            }
        }
    }

    fn slot(&mut self, r: usize, ty: Ty) -> String {
        self.slots.insert((r, ty));
        format!("%s{r}{}", ty.llvm())
    }

    fn conv(&mut self, v: &str, from: Ty, to: Ty) -> String {
        if from == to {
            return v.into();
        }
        let (fi, ti) = (from.int(), to.int());
        let i = if from == fi { v.into() } else { self.val(&format!("llvm.bitcast {v} : {} to {}", from.llvm(), fi.llvm())) };
        let i = match (fi, ti) {
            (Ty::I32, Ty::I64) => self.val(&format!("llvm.zext {i} : i32 to i64")),
            (Ty::I64, Ty::I32) => self.val(&format!("llvm.trunc {i} : i64 to i32")),
            _ => i,
        };
        if to == ti { i } else { self.val(&format!("llvm.bitcast {i} : {} to {}", ti.llvm(), to.llvm())) }
    }

    /// Register `r` at type `ty`.
    fn read(&mut self, r: u16, ty: Ty) -> String {
        let r = usize::from(r);
        match self.st.get(r).copied().unwrap_or(State::Unset) {
            State::Unset | State::Const(_) => {
                let bits = match self.st.get(r) {
                    Some(State::Const(k)) => *k,
                    _ => 0,
                };
                self.k(ty, bits)
            }
            State::Is(t) => {
                let s = self.slot(r, t);
                let v = self.val(&format!("llvm.load {s} : !llvm.ptr -> {}", t.llvm()));
                self.conv(&v, t, ty)
            }
        }
    }

    /// Puts `v` (a `ty`) in register `r`, which the dataflow says is then a `want`.
    fn write(&mut self, r: u16, v: &str, ty: Ty, want: Ty) {
        self.forget(r);
        let v = self.conv(v, ty, want);
        let s = self.slot(usize::from(r), want);
        self.stmt(&format!("llvm.store {v}, {s} : {}, !llvm.ptr", want.llvm()));
        if let Some(x) = self.st.get_mut(usize::from(r)) {
            *x = State::Is(want);
        }
    }

    /// What was known about register `r`'s value, which changes.
    fn forget(&mut self, r: u16) {
        if let Some(c) = self.conds.get_mut(usize::from(r)) {
            *c = None;
        }
        self.checked.retain(|&(x, _)| x != r);
    }

    /// The type the dataflow gives register `r` after instruction `pc`.
    fn after(&self, pc: usize, r: u16) -> Ty {
        let mut st = self.st.clone();
        let e = self.effect(pc);
        self.apply(&e, &mut st);
        match st.get(usize::from(r)) {
            Some(State::Is(t)) => *t,
            _ => Ty::I64,
        }
    }

    fn ptr(&mut self, addr: &str) -> String {
        self.val(&format!("llvm.inttoptr {addr} : i64 to !llvm.ptr"))
    }

    fn at(&mut self, base: &str, off: i64) -> String {
        if off == 0 {
            return self.ptr(base);
        }
        let o = self.k(Ty::I64, off.cast_unsigned());
        let a = self.val(&format!("llvm.add {base}, {o} : i64"));
        self.ptr(&a)
    }

    fn ctx_load(&mut self, off: i32) -> String {
        let p = self.at("%ctx", i64::from(off));
        self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"))
    }

    fn ctx_store(&mut self, off: i32, v: &str) {
        let p = self.at("%ctx", i64::from(off));
        self.stmt(&format!("llvm.store {v}, {p} : i64, !llvm.ptr"));
    }

    /// Reloads what a callback may have moved: where the number globals are, memory 0's base and length.
    fn reload_memory(&mut self) {
        if !self.cells.is_empty() {
            let table = self.ctx_load(WasmCtx::GLOBALS);
            for g in self.cells.clone() {
                let p = self.at(&table, i64::from(g) * 8);
                let c = self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"));
                self.stmt(&format!("llvm.store {c}, {} : i64, !llvm.ptr", Self::cell(g)));
                let ty = self.numeric(g).unwrap_or(Ty::I64).llvm();
                let p = self.ptr(&c);
                let v = self.val(&format!("llvm.load {p} : !llvm.ptr -> {ty}"));
                self.stmt(&format!("llvm.store {v}, {} : {ty}, !llvm.ptr", Self::cached(g)));
            }
        }
        if self.f.memory64.is_none() {
            return;
        }
        let b = self.ctx_load(WasmCtx::MEM_BASE);
        self.stmt(&format!("llvm.store {b}, {} : i64, !llvm.ptr", Self::MEM_BASE));
        let l = self.ctx_load(WasmCtx::MEM_LEN);
        self.stmt(&format!("llvm.store {l}, {} : i64, !llvm.ptr", Self::MEM_LEN));
    }

    /// Calls the callback at `addr` with words, for a word.
    fn call(&mut self, addr: u64, args: &[String]) -> String {
        let f = self.k(Ty::I64, addr);
        self.call_at(&f, args)
    }

    fn call_at(&mut self, f: &str, args: &[String]) -> String {
        let p = self.ptr(f);
        let tys = vec!["i64"; args.len()].join(", ");
        self.val(&format!("llvm.call {p}({}) : !llvm.ptr, ({tys}) -> i64", args.join(", ")))
    }

    fn icmp(&mut self, p: &str, a: &str, b: &str, ty: Ty) -> String {
        self.val(&format!("llvm.icmp \"{p}\" {a}, {b} : {}", ty.llvm()))
    }

    /// Continues when `c` is false; otherwise returns status `s`.
    fn exit_if(&mut self, c: &str, s: &str) {
        let (out, stay) = (self.label(), self.label());
        self.stmt(&format!("llvm.cond_br {c}, {out}, {stay}"));
        self.block(&out);
        self.stmt(&format!("llvm.return {s} : i64"));
        self.block(&stay);
    }

    /// Returns `s` when it is not `RETURNED`.
    fn check(&mut self, s: &str) {
        let z = self.k(Ty::I64, 0);
        let c = self.icmp("ne", s, &z, Ty::I64);
        self.exit_if(&c, s);
    }

    /// Traps with `code` when `c`.
    fn trap_if(&mut self, c: &str, code: u64) {
        self.traps.insert(code);
        let stay = self.label();
        self.stmt(&format!("llvm.cond_br {c}, ^trap{code}, {stay}"));
        self.block(&stay);
    }

    fn trap(&mut self, code: u64) {
        self.traps.insert(code);
        self.stmt(&format!("llvm.br ^trap{code}"));
    }

    /// The address of register `r` in the register file.
    fn file(&mut self, r: usize) -> String {
        let off = i64::try_from(r * 8).unwrap_or(0);
        self.at("%file", off)
    }

    /// The address of register `r` in the register file, as a word.
    fn file_word(&mut self, r: usize) -> String {
        if r == 0 {
            return String::from("%file");
        }
        let off = self.k(Ty::I64, u64::try_from(r * 8).unwrap_or(0));
        self.val(&format!("llvm.add %file, {off} : i64"))
    }

    /// Writes the registers `rs` (that something may read) to the register file, as words.
    fn spill(&mut self, rs: impl IntoIterator<Item = usize>) {
        for r in rs {
            if r >= self.n || self.st.get(r) == Some(&State::Unset) {
                continue;
            }
            let v = self.read(u16::try_from(r).unwrap_or(0), Ty::I64);
            let p = self.file(r);
            self.stmt(&format!("llvm.store {v}, {p} : i64, !llvm.ptr"));
        }
    }

    /// Reads the registers `rs` back from the register file.
    fn unspill(&mut self, rs: &[u16]) {
        for &r in rs {
            if usize::from(r) >= self.n {
                continue;
            }
            let p = self.file(usize::from(r));
            let v = self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"));
            self.write(r, &v, Ty::I64, Ty::I64);
        }
    }

    /// The effective address of a memory access to `[a + offset]` for `size` bytes, bounds checked.
    fn address(&mut self, a: u16, offset: u64, size: u64) -> String {
        if self.f.memory64 == Some(true) {
            return self.address64(a, offset, size);
        }
        // A 32-bit index and offset: `index + offset + size` cannot overflow, and the length is below 2^63, so
        // `index > length - (offset + size)` (signed) is the check.
        let idx = self.read(a, Ty::I32);
        let idx = self.conv(&idx, Ty::I32, Ty::I64);
        let reach = offset + size;
        if !self.checked.iter().any(|&(r, e)| r == a && e >= reach) {
            let len = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::MEM_LEN));
            let k = self.k(Ty::I64, reach);
            let lim = self.val(&format!("llvm.sub {len}, {k} : i64"));
            let out = self.icmp("sgt", &idx, &lim, Ty::I64);
            self.trap_if(&out, WasmCtx::OUT_OF_BOUNDS);
            self.checked.retain(|&(r, _)| r != a);
            self.checked.push((a, reach));
        }
        let base = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::MEM_BASE));
        let at = self.val(&format!("llvm.add {base}, {idx} : i64"));
        self.at(&at, i64::try_from(offset).unwrap_or(0))
    }

    /// `address` for a 64-bit memory: the sums may overflow.
    fn address64(&mut self, a: u16, offset: u64, size: u64) -> String {
        let oob = WasmCtx::OUT_OF_BOUNDS;
        let idx = self.read(a, Ty::I64);
        let off = self.k(Ty::I64, offset);
        let ea = self.val(&format!("llvm.add {idx}, {off} : i64"));
        let over = self.icmp("ult", &ea, &idx, Ty::I64);
        self.trap_if(&over, oob);
        let n = self.k(Ty::I64, size);
        let end = self.val(&format!("llvm.add {ea}, {n} : i64"));
        let over = self.icmp("ult", &end, &ea, Ty::I64);
        self.trap_if(&over, oob);
        let len = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::MEM_LEN));
        let out = self.icmp("ugt", &end, &len, Ty::I64);
        self.trap_if(&out, oob);
        let base = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::MEM_BASE));
        let at = self.val(&format!("llvm.add {base}, {ea} : i64"));
        self.ptr(&at)
    }

    /// Before leaving for block `t`: what `t` expects in its slots.
    fn edge(&mut self, t: usize) {
        let Some(want) = self.entry[t].clone() else { return };
        for (r, w) in want.into_iter().enumerate() {
            let State::Is(ty) = w else { continue };
            if self.st[r] != State::Is(ty) {
                let saved = self.st[r];
                let v = self.read(u16::try_from(r).unwrap_or(0), ty);
                self.write(u16::try_from(r).unwrap_or(0), &v, ty, ty);
                self.st[r] = saved;
            }
        }
    }

    fn goto(&mut self, t: usize) {
        self.edge(t);
        self.stmt(&format!("llvm.br ^b{t}"));
    }

    /// Branches to `t` when `c`, else falls to `pc + 1`.
    fn branch(&mut self, c: &str, t: usize, pc: usize) {
        self.branch2(c, t, pc + 1);
    }

    /// Branches to `yes` when `c`, else to `no`.
    fn branch2(&mut self, c: &str, yes: usize, no: usize) {
        self.edge(yes);
        self.edge(no);
        self.stmt(&format!("llvm.cond_br {c}, ^b{yes}, ^b{no}"));
    }

    /// A shift count `b` masked to the width (`bits` = width - 1); folded when it is known.
    fn masked(&mut self, b: &str, ty: Ty, bits: u64) -> String {
        if let Some(k) = self.known.get(b).copied() {
            return self.k(ty, k & bits);
        }
        let m = self.k(ty, bits);
        self.val(&format!("llvm.and {b}, {m} : {}", ty.llvm()))
    }

    fn int_bin(&mut self, op: Op, a: &str, b: &str, ty: Ty) -> String {
        use Op as O;
        let t = ty.llvm();
        let bits = if ty == Ty::I32 { 31 } else { 63 };
        let name = match op {
            O::Add32 | O::Add64 => "add",
            O::Sub32 | O::Sub64 => "sub",
            O::Mul32 | O::Mul64 => "mul",
            O::And32 | O::And64 => "and",
            O::Or32 | O::Or64 => "or",
            O::Xor32 | O::Xor64 => "xor",
            O::Shl32 | O::Shl64 | O::Sar32 | O::Sar64 | O::Shr32 | O::Shr64 => {
                let s = self.masked(b, ty, bits);
                let name = match op {
                    O::Shl32 | O::Shl64 => "shl",
                    O::Sar32 | O::Sar64 => "ashr",
                    _ => "lshr",
                };
                return self.val(&format!("llvm.{name} {a}, {s} : {t}"));
            }
            O::Rotl | O::Rotl64 | O::Rotr | O::Rotr64 => {
                let s = self.masked(b, ty, bits);
                let back = match self.known.get(&s).copied() {
                    Some(k) => self.k(ty, k.wrapping_neg() & bits),
                    None => {
                        let m = self.k(ty, bits);
                        let z = self.k(ty, 0);
                        let neg = self.val(&format!("llvm.sub {z}, {s} : {t}"));
                        self.val(&format!("llvm.and {neg}, {m} : {t}"))
                    }
                };
                let (l, r) = if matches!(op, O::Rotl | O::Rotl64) { (s, back) } else { (back, s) };
                let x = self.val(&format!("llvm.shl {a}, {l} : {t}"));
                let y = self.val(&format!("llvm.lshr {a}, {r} : {t}"));
                return self.val(&format!("llvm.or {x}, {y} : {t}"));
            }
            O::DivS | O::DivS64 | O::RemS | O::RemS64 | O::DivU | O::DivU64 | O::RemU | O::RemU64 => {
                let z = self.k(ty, 0);
                let divisor = self.known.get(b).copied();
                if divisor.is_none_or(|k| k == 0) {
                    let zero = self.icmp("eq", b, &z, ty);
                    self.trap_if(&zero, 1);
                }
                let signed = matches!(op, O::DivS | O::DivS64 | O::RemS | O::RemS64);
                let rem = matches!(op, O::RemS | O::RemS64 | O::RemU | O::RemU64);
                let all = if ty == Ty::I32 { 0xFFFF_FFFF } else { u64::MAX };
                // A known divisor other than -1 neither overflows nor needs `rem`'s care.
                if signed && divisor.is_none_or(|k| k == all) {
                    let m1 = self.k(ty, u64::MAX);
                    let minus = self.icmp("eq", b, &m1, ty);
                    let min = self.k(ty, if ty == Ty::I32 { 0x8000_0000 } else { 1 << 63 });
                    let at_min = self.icmp("eq", a, &min, ty);
                    if rem {
                        // `x rem -1` is 0, and the division must not overflow.
                        let one = self.k(ty, 1);
                        let safe = self.val(&format!("llvm.select {minus}, {one}, {b} : i1, {t}"));
                        let r = self.val(&format!("llvm.srem {a}, {safe} : {t}"));
                        return self.val(&format!("llvm.select {minus}, {z}, {r} : i1, {t}"));
                    }
                    let over = self.val(&format!("llvm.and {minus}, {at_min} : i1"));
                    self.trap_if(&over, 2);
                }
                let name = match (signed, rem) {
                    (true, false) => "sdiv",
                    (true, true) => "srem",
                    (false, false) => "udiv",
                    (false, true) => "urem",
                };
                return self.val(&format!("llvm.{name} {a}, {b} : {t}"));
            }
            _ => unreachable!("an integer binary operation"),
        };
        self.val(&format!("llvm.{name} {a}, {b} : {t}"))
    }

    fn cmp_pred(op: Op) -> &'static str {
        use Op as O;
        match op {
            O::Seq32 | O::Seq64 | O::RefEq => "eq",
            O::Sne32 | O::Sne64 => "ne",
            O::Slt32 | O::Slt64 => "slt",
            O::SltU | O::SltU64 => "ult",
            O::Sgt32 | O::Sgt64 => "sgt",
            O::SgtU | O::SgtU64 => "ugt",
            O::Sle32 | O::Sle64 => "sle",
            O::SleU | O::SleU64 => "ule",
            O::Sge32 | O::Sge64 => "sge",
            _ => "uge",
        }
    }

    /// A comparison's `i1` as wasm's 0 / 1.
    fn bool32(&mut self, c: &str) -> String {
        self.pending = Some(c.into());
        self.val(&format!("llvm.zext {c} : i1 to i32"))
    }

    fn signed(op: Op) -> bool {
        use Op as O;
        matches!(op, O::I32SConvertF32 | O::I32SConvertF64 | O::I64SConvertF32 | O::I64SConvertF64 | O::I32SConvertSatF32 | O::I32SConvertSatF64 | O::I64SConvertSatF32 | O::I64SConvertSatF64)
    }

    /// The set bits of `x` (an integer of type `ty`), in a few shifts and masks: A64 has no scalar `cnt`.
    fn popcount(&mut self, x: &str, ty: Ty) -> String {
        let t = ty.llvm();
        let bits: u64 = if ty == Ty::I32 { 32 } else { 64 };
        let rep = |b: u64| if bits == 32 { b & 0xFFFF_FFFF } else { b };
        let (m1, m2, m4, h01) = (rep(0x5555_5555_5555_5555), rep(0x3333_3333_3333_3333), rep(0x0F0F_0F0F_0F0F_0F0F), rep(0x0101_0101_0101_0101));
        let one = self.k(ty, 1);
        let two = self.k(ty, 2);
        let four = self.k(ty, 4);
        let k1 = self.k(ty, m1);
        let k2 = self.k(ty, m2);
        let k4 = self.k(ty, m4);
        let kh = self.k(ty, h01);
        let top = self.k(ty, bits - 8);
        let s1 = self.val(&format!("llvm.lshr {x}, {one} : {t}"));
        let a1 = self.val(&format!("llvm.and {s1}, {k1} : {t}"));
        let x1 = self.val(&format!("llvm.sub {x}, {a1} : {t}"));
        let l2 = self.val(&format!("llvm.and {x1}, {k2} : {t}"));
        let s2 = self.val(&format!("llvm.lshr {x1}, {two} : {t}"));
        let r2 = self.val(&format!("llvm.and {s2}, {k2} : {t}"));
        let x2 = self.val(&format!("llvm.add {l2}, {r2} : {t}"));
        let s4 = self.val(&format!("llvm.lshr {x2}, {four} : {t}"));
        let a4 = self.val(&format!("llvm.add {x2}, {s4} : {t}"));
        let x4 = self.val(&format!("llvm.and {a4}, {k4} : {t}"));
        let m = self.val(&format!("llvm.mul {x4}, {kh} : {t}"));
        self.val(&format!("llvm.lshr {m}, {top} : {t}"))
    }

    /// A float `x` (of type `from`) to an integer `to`, toward zero: a trapping conversion traps on NaN and on what
    /// does not fit, a saturating one gives 0 for NaN and the nearest bound for what does not fit.
    fn truncate(&mut self, x: &str, from: Ty, to: Ty, signed: bool, saturate: bool) -> String {
        let f = from.llvm();
        let bits = if to == Ty::I32 { 32 } else { 64 };
        // What fits is strictly between `lo` and `hi`: both are exact in either float type.
        let hi: f64 = if signed { 2f64.powi(bits - 1) } else { 2f64.powi(bits) };
        let min: f64 = if signed { -hi } else { 0.0 };
        // The largest float whose truncation is below `min`: `min - 1` when the float type holds it.
        let lo = match from {
            Ty::F32 => {
                let m = min as f32;
                if m - 1.0 == m { f64::from(m.next_down()) } else { f64::from(m - 1.0) }
            }
            _ => {
                if min - 1.0 == min {
                    min.next_down()
                } else {
                    min - 1.0
                }
            }
        };
        let fk = |me: &mut Self, v: f64| match from {
            Ty::F32 => me.k(Ty::F32, u64::from((v as f32).to_bits())),
            _ => me.k(Ty::F64, v.to_bits()),
        };
        let (klo, khi) = (fk(self, lo), fk(self, hi));
        let conv = if signed { "fptosi" } else { "fptoui" };
        if !saturate {
            let nan = self.val(&format!("llvm.fcmp \"uno\" {x}, {x} : {f}"));
            self.trap_if(&nan, 3);
            let under = self.val(&format!("llvm.fcmp \"ole\" {x}, {klo} : {f}"));
            let over = self.val(&format!("llvm.fcmp \"oge\" {x}, {khi} : {f}"));
            let out = self.val(&format!("llvm.or {under}, {over} : i1"));
            self.trap_if(&out, 2);
            return self.val(&format!("llvm.{conv} {x} : {f} to {}", to.llvm()));
        }
        // A64's `fcvtzs` / `fcvtzu` saturate at 64 bits and give 0 for NaN: clamp in the float domain first so that
        // the result is right however the conversion is selected.
        let fmin = fk(self, min);
        // The largest float below the bound.
        let fmax = match from {
            Ty::F32 => fk(self, f64::from((hi as f32).next_down())),
            _ => fk(self, hi.next_down()),
        };
        let nan = self.val(&format!("llvm.fcmp \"uno\" {x}, {x} : {f}"));
        let zero = fk(self, 0.0);
        let y = self.val(&format!("llvm.select {nan}, {zero}, {x} : i1, {f}"));
        let low = self.val(&format!("llvm.fcmp \"olt\" {y}, {fmin} : {f}"));
        let y = self.val(&format!("llvm.select {low}, {fmin}, {y} : i1, {f}"));
        let high = self.val(&format!("llvm.fcmp \"ogt\" {y}, {fmax} : {f}"));
        let r = self.val(&format!("llvm.{conv} {y} : {f} to {}", to.llvm()));
        let top = if signed {
            (1u64 << (bits - 1)) - 1
        } else if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let ktop = self.k(to, top);
        self.val(&format!("llvm.select {high}, {ktop}, {r} : i1, {}", to.llvm()))
    }

    /// A scalar operation machine code computes itself.
    fn compute(&mut self, op: Op, w: Insn) -> Lowering<(String, Ty)> {
        use Op as O;
        let ty = native(op).ok_or_else(|| Refused(format!("{op:?}")))?;
        let ot = operand(op);
        let [_, q, r] = op.spec().args();
        let a = if q == Arg::Reg { self.read(w.a(), ot) } else { String::new() };
        let b = if r == Arg::Reg { self.read(w.b(), ot) } else { String::new() };
        let t = ot.llvm();
        let v = match op {
            O::Add32 | O::Sub32 | O::Mul32 | O::And32 | O::Or32 | O::Xor32 | O::Shl32 | O::Sar32 | O::Shr32 | O::Rotl | O::Rotr | O::DivS | O::DivU | O::RemS | O::RemU => {
                self.int_bin(op, &a, &b, Ty::I32)
            }
            O::Add64 | O::Sub64 | O::Mul64 | O::And64 | O::Or64 | O::Xor64 | O::Shl64 | O::Sar64 | O::Shr64 | O::Rotl64 | O::Rotr64 | O::DivS64 | O::DivU64 | O::RemS64 | O::RemU64 => {
                self.int_bin(op, &a, &b, Ty::I64)
            }
            O::Seq32
            | O::Sne32
            | O::Slt32
            | O::SltU
            | O::Sgt32
            | O::SgtU
            | O::Sle32
            | O::SleU
            | O::Sge32
            | O::SgeU
            | O::Seq64
            | O::Sne64
            | O::Slt64
            | O::SltU64
            | O::Sgt64
            | O::SgtU64
            | O::Sle64
            | O::SleU64
            | O::Sge64
            | O::SgeU64
            | O::RefEq => {
                let c = self.icmp(Self::cmp_pred(op), &a, &b, ot);
                self.bool32(&c)
            }
            O::Eqz | O::Eqz64 | O::RefIsNull => {
                let z = self.k(ot, 0);
                let c = self.icmp("eq", &a, &z, ot);
                self.bool32(&c)
            }
            O::RefAsNonNull => {
                let z = self.k(Ty::I64, 0);
                let c = self.icmp("eq", &a, &z, Ty::I64);
                self.trap_if(&c, 9);
                a
            }
            O::Sext8 | O::Sext16 | O::Sext8To64 | O::Sext16To64 | O::Sext32To64 => {
                let n = match op {
                    O::Sext8 | O::Sext8To64 => "i8",
                    O::Sext16 | O::Sext16To64 => "i16",
                    _ => "i32",
                };
                let x = self.val(&format!("llvm.trunc {a} : {t} to {n}"));
                self.val(&format!("llvm.sext {x} : {n} to {t}"))
            }
            O::WrapI64 => self.val(&format!("llvm.trunc {a} : i64 to i32")),
            O::ExtendI32S => self.val(&format!("llvm.sext {a} : i32 to i64")),
            O::ExtendI32U => self.val(&format!("llvm.zext {a} : i32 to i64")),
            O::FAdd | O::FSub | O::FMul | O::FDiv | O::F32Add | O::F32Sub | O::F32Mul | O::F32Div => {
                let name = match op {
                    O::FAdd | O::F32Add => "fadd",
                    O::FSub | O::F32Sub => "fsub",
                    O::FMul | O::F32Mul => "fmul",
                    _ => "fdiv",
                };
                self.val(&format!("llvm.{name} {a}, {b} : {t}"))
            }
            O::FNeg | O::FAbs | O::FCopySign | O::F32Neg | O::F32Abs | O::F32CopySign => {
                let it = ot.int();
                let sign = if it == Ty::I32 { 0x8000_0000 } else { 1 << 63 };
                let x = self.conv(&a, ot, it);
                let i = it.llvm();
                let bits = match op {
                    O::FNeg | O::F32Neg => {
                        let s = self.k(it, sign);
                        self.val(&format!("llvm.xor {x}, {s} : {i}"))
                    }
                    O::FAbs | O::F32Abs => {
                        let m = self.k(it, !sign);
                        self.val(&format!("llvm.and {x}, {m} : {i}"))
                    }
                    _ => {
                        let y = self.conv(&b, ot, it);
                        let m = self.k(it, !sign);
                        let s = self.k(it, sign);
                        let mag = self.val(&format!("llvm.and {x}, {m} : {i}"));
                        let sg = self.val(&format!("llvm.and {y}, {s} : {i}"));
                        self.val(&format!("llvm.or {mag}, {sg} : {i}"))
                    }
                };
                self.conv(&bits, it, ot)
            }
            O::FEq | O::FNe | O::FLt | O::FGt | O::FLe | O::FGe | O::F32Eq | O::F32Ne | O::F32Lt | O::F32Gt | O::F32Le | O::F32Ge => {
                let p = match op {
                    O::FEq | O::F32Eq => "oeq",
                    O::FNe | O::F32Ne => "une",
                    O::FLt | O::F32Lt => "olt",
                    O::FGt | O::F32Gt => "ogt",
                    O::FLe | O::F32Le => "ole",
                    _ => "oge",
                };
                let c = self.val(&format!("llvm.fcmp \"{p}\" {a}, {b} : {t}"));
                self.bool32(&c)
            }
            O::F32SConvertI32 | O::F32SConvertI64 | O::F64SConvertI32 | O::F64SConvertI64 => self.val(&format!("llvm.sitofp {a} : {t} to {}", ty.llvm())),
            O::F32UConvertI32 | O::F32UConvertI64 | O::F64UConvertI32 | O::F64UConvertI64 => self.val(&format!("llvm.uitofp {a} : {t} to {}", ty.llvm())),
            O::F32ConvertF64 => self.val(&format!("llvm.fptrunc {a} : f64 to f32")),
            O::F64ConvertF32 => self.val(&format!("llvm.fpext {a} : f32 to f64")),
            O::I32ReinterpretF32 | O::F32ReinterpretI32 | O::I64ReinterpretF64 | O::F64ReinterpretI64 => self.conv(&a, ot, ty),
            O::Clz | O::Clz64 | O::Ctz | O::Ctz64 => {
                let name = if matches!(op, O::Clz | O::Clz64) { "ctlz" } else { "cttz" };
                self.val(&format!("\"llvm.intr.{name}\"({a}) <{{is_zero_poison = false}}> : ({t}) -> {t}"))
            }
            O::Popcnt | O::Popcnt64 => self.popcount(&a, ot),
            O::FMin | O::FMax | O::F32Min | O::F32Max => {
                let name = if matches!(op, O::FMin | O::F32Min) { "minimum" } else { "maximum" };
                self.val(&format!("llvm.intr.{name}({a}, {b}) : ({t}, {t}) -> {t}"))
            }
            O::FSqrt | O::FCeil | O::FFloor | O::FTrunc | O::FNearest | O::F32Sqrt | O::F32Ceil | O::F32Floor | O::F32Trunc | O::F32Nearest => {
                let name = match op {
                    O::FSqrt | O::F32Sqrt => "sqrt",
                    O::FCeil | O::F32Ceil => "ceil",
                    O::FFloor | O::F32Floor => "floor",
                    O::FTrunc | O::F32Trunc => "trunc",
                    _ => "roundeven",
                };
                self.val(&format!("llvm.intr.{name}({a}) : ({t}) -> {t}"))
            }
            O::I32SConvertF32 | O::I32UConvertF32 | O::I32SConvertF64 | O::I32UConvertF64 | O::I64SConvertF32 | O::I64UConvertF32 | O::I64SConvertF64 | O::I64UConvertF64 => {
                self.truncate(&a, ot, ty, Self::signed(op), false)
            }
            O::I32SConvertSatF32 | O::I32UConvertSatF32 | O::I32SConvertSatF64 | O::I32UConvertSatF64 | O::I64SConvertSatF32 | O::I64UConvertSatF32 | O::I64SConvertSatF64 | O::I64UConvertSatF64 => {
                self.truncate(&a, ot, ty, Self::signed(op), true)
            }
            _ => return Err(Refused(format!("{op:?} is not computed"))),
        };
        Ok((v, ty))
    }

    fn op(&mut self, pc: usize) -> Lowering<()> {
        use Op as O;
        let w = self.insn(pc);
        let op = w.op().ok_or_else(|| Refused(format!("pc {pc}")))?;
        let (d, a, b) = (w.d(), w.a(), w.b());
        let at = |off: i64| usize::try_from(i64::try_from(pc).unwrap_or(0) + off).unwrap_or(usize::MAX);
        match op {
            O::Mov if matches!(self.st.get(usize::from(a)), Some(State::Is(_))) => {
                let Some(&State::Is(t)) = self.st.get(usize::from(a)) else { return Err(Refused("mov".into())) };
                let v = self.read(a, t);
                self.write(d, &v, t, t);
            }
            O::Mov | O::LoadInt32 | O::LoadInt64 | O::LoadBits | O::RefNull if !matches!(self.effect(pc), Effect::Reload(_)) => {
                let e = self.effect(pc);
                let mut st = core::mem::take(&mut self.st);
                self.apply(&e, &mut st);
                self.st = st;
                self.forget(d);
            }
            O::Select => {
                let want = self.after(pc, d);
                let t = match self.conds.get(usize::from(d)).cloned().flatten() {
                    Some(c) => c,
                    None => {
                        let c = self.read(d, Ty::I32);
                        let z = self.k(Ty::I32, 0);
                        self.icmp("ne", &c, &z, Ty::I32)
                    }
                };
                let (x, y) = (self.read(a, want), self.read(b, want));
                let v = self.val(&format!("llvm.select {t}, {x}, {y} : i1, {}", want.llvm()));
                self.write(d, &v, want, want);
            }
            O::Jump => self.goto(at(i64::from(w.off()))),
            O::JumpLong => self.goto(at(i64::from(w.imm32().cast_signed()))),
            O::JumpIfZero | O::JumpIfNonZero if self.conds.get(usize::from(a)).is_some_and(Option::is_some) => {
                let c = self.conds[usize::from(a)].clone().unwrap_or_default();
                let (t, next) = (at(i64::from(w.off())), pc + 1);
                if op == O::JumpIfNonZero { self.branch2(&c, t, next) } else { self.branch2(&c, next, t) }
            }
            O::JumpIfZero | O::JumpIfNonZero | O::BrOnNull | O::BrOnNonNull => {
                let ty = if matches!(op, O::BrOnNull | O::BrOnNonNull) { Ty::I64 } else { Ty::I32 };
                let x = self.read(a, ty);
                let z = self.k(ty, 0);
                let p = if matches!(op, O::JumpIfZero | O::BrOnNull) { "eq" } else { "ne" };
                let c = self.icmp(p, &x, &z, ty);
                self.branch(&c, at(i64::from(w.off())), pc);
            }
            O::JumpTable32 => {
                let Some(Constant::JumpTable(cases)) = self.f.code.constants.get(usize::from(b)).cloned() else { return Err(Refused("a jump table".into())) };
                let x = self.read(a, Ty::I32);
                // Runs of equal targets over 0..len; anything else falls through.
                let mut runs: Vec<(u64, usize)> = Vec::new();
                for (k, &o) in cases.iter().enumerate() {
                    let t = if o == u32::MAX { pc + 1 } else { at(i64::from(o)) };
                    if runs.last().is_none_or(|&(_, last)| last != t) {
                        runs.push((u64::try_from(k).unwrap_or(0), t));
                    }
                }
                let len = self.k(Ty::I32, u64::try_from(cases.len()).unwrap_or(0));
                let out = self.icmp("uge", &x, &len, Ty::I32);
                let (fall, inside) = (self.label(), self.label());
                self.stmt(&format!("llvm.cond_br {out}, {fall}, {inside}"));
                self.block(&fall);
                self.goto(pc + 1);
                self.block(&inside);
                self.search(&x, &runs);
            }
            O::ReturnN => {
                for i in 0..b {
                    let v = self.read(a + i, Ty::I64);
                    let p = self.at("%io", i64::from(i) * 8);
                    self.stmt(&format!("llvm.store {v}, {p} : i64, !llvm.ptr"));
                }
                let z = self.k(Ty::I64, WasmCtx::RETURNED);
                self.stmt(&format!("llvm.return {z} : i64"));
            }
            O::Unreachable => self.trap(0),
            O::GlobalGet | O::GlobalSet => self.global(pc, op == O::GlobalSet, w)?,
            O::CallFunction | O::CallIndirect | O::CallRef => self.call_op(pc, op, w)?,
            _ if self.direct_memory(op) => {
                let offset = u64::from(b);
                if let Some((mem, size, ext, ty)) = load(op) {
                    let p = self.address(a, offset, size);
                    let v = self.val(&format!("llvm.load {p} : !llvm.ptr -> {mem}"));
                    let v = match ext {
                        None => v,
                        Some(true) => self.val(&format!("llvm.sext {v} : {mem} to {}", ty.llvm())),
                        Some(false) => self.val(&format!("llvm.zext {v} : {mem} to {}", ty.llvm())),
                    };
                    self.write(d, &v, ty, ty);
                } else if let Some((mem, size, ty)) = store(op) {
                    let v = self.read(d, ty);
                    let v = if mem == ty.llvm() { v } else { self.val(&format!("llvm.trunc {v} : {} to {mem}", ty.llvm())) };
                    let p = self.address(a, offset, size);
                    self.stmt(&format!("llvm.store {v}, {p} : {mem}, !llvm.ptr"));
                }
            }
            _ if native(op).is_some() && load(op).is_none() => {
                self.pending = None;
                let (v, ty) = self.compute(op, w)?;
                let want = self.after(pc, d);
                self.write(d, &v, ty, want);
                if let (Some(c), Some(slot)) = (self.pending.take(), self.conds.get_mut(usize::from(d))) {
                    *slot = Some(c);
                }
            }
            O::ReturnCall | O::ReturnCallIndirect | O::ReturnCallRef => {
                self.step(pc)?;
                for i in 0..self.f.results {
                    let p = self.file(usize::try_from(i).unwrap_or(0));
                    let v = self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"));
                    let q = self.at("%io", i64::from(i) * 8);
                    self.stmt(&format!("llvm.store {v}, {q} : i64, !llvm.ptr"));
                }
                let z = self.k(Ty::I64, WasmCtx::RETURNED);
                self.stmt(&format!("llvm.return {z} : i64"));
            }
            _ if op.spec().fmt() == Fmt::B => return Err(Refused(format!("pc {pc}: {op:?}"))),
            _ => {
                self.step(pc)?;
                if !falls(op) {
                    let s = self.ctx_load(WasmCtx::STATUS);
                    self.stmt(&format!("llvm.return {s} : i64"));
                }
            }
        }
        Ok(())
    }

    /// Branches on `x` (below the table's length) by binary search over `runs`: each `(first value, target)` holds up
    /// to the next one's first value.
    fn search(&mut self, x: &str, runs: &[(u64, usize)]) {
        match runs {
            [] => {}
            [(_, t)] => self.goto(*t),
            _ => {
                let mid = runs.len() / 2;
                let k = self.k(Ty::I32, runs[mid].0);
                let c = self.icmp("ult", x, &k, Ty::I32);
                let (lo, hi) = (self.label(), self.label());
                self.stmt(&format!("llvm.cond_br {c}, {lo}, {hi}"));
                self.block(&lo);
                self.search(x, &runs[..mid]);
                self.block(&hi);
                self.search(x, &runs[mid..]);
            }
        }
    }

    /// `global.get` / `global.set`: a number from its slot, a set also written through to its word; a reference
    /// or a `v128` through the `global` callback.
    fn global(&mut self, pc: usize, set: bool, w: Insn) -> Lowering<()> {
        let (d, g) = (w.d(), w.imm32());
        if let Some(ty) = self.numeric(g) {
            let t = ty.llvm();
            if set {
                let v = self.read(d, ty);
                self.stmt(&format!("llvm.store {v}, {} : {t}, !llvm.ptr", Self::cached(g)));
                // The whole word: a narrower number is zero-extended in it.
                let v = self.conv(&v, ty, Ty::I64);
                let c = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::cell(g)));
                let p = self.ptr(&c);
                self.stmt(&format!("llvm.store {v}, {p} : i64, !llvm.ptr"));
                // Two imports may be the same global: one of the same type at the same address takes the value too.
                let v = self.val(&format!("llvm.load {} : !llvm.ptr -> {t}", Self::cached(g)));
                for h in self.cells.clone() {
                    if h == g || self.numeric(h) != Some(ty) {
                        continue;
                    }
                    let ch = self.val(&format!("llvm.load {} : !llvm.ptr -> i64", Self::cell(h)));
                    let same = self.icmp("eq", &ch, &c, Ty::I64);
                    let old = self.val(&format!("llvm.load {} : !llvm.ptr -> {t}", Self::cached(h)));
                    let new = self.val(&format!("llvm.select {same}, {v}, {old} : i1, {t}"));
                    self.stmt(&format!("llvm.store {new}, {} : {t}, !llvm.ptr", Self::cached(h)));
                }
            } else {
                let v = self.val(&format!("llvm.load {} : !llvm.ptr -> {t}", Self::cached(g)));
                self.write(d, &v, ty, ty);
            }
            return Ok(());
        }
        let (r, high) = (usize::from(d), usize::from(d) + 1);
        self.spill(if set { vec![r, high] } else { Vec::new() });
        let idx = self.k(Ty::I64, u64::from(g));
        let regs = self.file_word(r);
        let flag = self.k(Ty::I64, u64::from(set));
        let cb = self.cb.global;
        self.call(cb, &[String::from("%ctx"), idx, regs, flag]);
        if !set {
            let high_live = high < self.n && self.live[pc + 1].get(high);
            let live: Vec<u16> = if high_live { vec![d, d + 1] } else { vec![d] };
            self.unspill(&live);
        }
        Ok(())
    }

    /// Hands instruction `pc` to the interpreter over the register file.
    fn step(&mut self, pc: usize) -> Lowering<()> {
        self.spill(0..self.n);
        let k = self.k(Ty::I64, u64::try_from(pc).unwrap_or(0));
        let regs = self.val("llvm.ptrtoint %fileptr : !llvm.ptr to i64");
        let code = self.k(Ty::I64, self.f.this);
        let cb = self.cb.step;
        let s = self.call(cb, &[String::from("%ctx"), k, regs, code]);
        self.check(&s);
        self.reload_memory();
        let e = self.effect(pc);
        if let Effect::Reload(rs) = e {
            self.unspill(&rs);
        }
        Ok(())
    }

    fn call_op(&mut self, pc: usize, op: Op, w: Insn) -> Lowering<()> {
        let (from, to) = self.window(op, w).ok_or_else(|| Refused("a call".into()))?;
        let ctx = String::from("%ctx");
        let s = match op {
            Op::CallFunction => {
                let index = u64::from(w.d());
                match index.checked_sub(u64::from(self.f.imports)) {
                    Some(local) => self.direct(self.f.entries + local * 8, index, from, to),
                    None => {
                        self.spill(from..to);
                        let args = self.file_word(from);
                        let i = self.k(Ty::I64, index);
                        let cb = self.cb.call;
                        self.call(cb, &[ctx, i, args])
                    }
                }
            }
            Op::CallIndirect => {
                let Some(&Constant::Indirect { table, ty }) = self.f.code.constants.get(usize::from(w.d())) else { return Err(Refused("call.ind without its type".into())) };
                self.spill(from..to);
                let args = self.file_word(from);
                let packed = self.k(Ty::I64, (u64::from(table) << 32) | u64::from(ty));
                let x = self.read(u16::try_from(to - 1).unwrap_or(0), Ty::I64);
                let cb = self.cb.indirect;
                self.call(cb, &[ctx, packed, x, args])
            }
            _ => {
                self.spill(from..to);
                let args = self.file_word(from);
                let z = self.k(Ty::I64, 0);
                let x = self.read(u16::try_from(to - 1).unwrap_or(0), Ty::I64);
                let cb = self.cb.call_ref;
                self.call(cb, &[ctx, z, x, args])
            }
        };
        self.check(&s);
        self.reload_memory();
        if let Effect::Reload(rs) = self.effect(pc) {
            self.unspill(&rs);
        }
        Ok(())
    }

    /// A call to a function of this module with the argument words in registers `from..to`: straight into its
    /// machine code when it has some and the native stack is above `WasmCtx::limit`, else through `call`.
    fn direct(&mut self, cell: u64, index: u64, from: usize, to: usize) -> String {
        let c = self.k(Ty::I64, cell);
        let p = self.ptr(&c);
        let entry = self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"));
        let z = self.k(Ty::I64, 0);
        let none = self.icmp("eq", &entry, &z, Ty::I64);
        let (room, fast, slow, join) = (self.label(), self.label(), self.label(), self.label());
        self.stmt(&format!("llvm.cond_br {none}, {slow}, {room}"));
        self.block(&room);
        let limit = self.ctx_load(WasmCtx::LIMIT);
        let deep = self.icmp("ult", "%file", &limit, Ty::I64);
        self.stmt(&format!("llvm.cond_br {deep}, {slow}, {fast}"));
        self.block(&fast);
        self.spill(from + WasmCtx::PARAMS..to);
        let mut args = vec![String::from("%ctx"), self.file_word(from)];
        // The callee reads no more parameter registers than the window has words.
        for r in from..to.min(from + WasmCtx::PARAMS) {
            let v = self.read(u16::try_from(r).unwrap_or(0), Ty::I64);
            args.push(v);
        }
        let s1 = self.call_at(&entry, &args);
        self.stmt(&format!("llvm.br {join}({s1} : i64)"));
        self.block(&slow);
        self.spill(from..to);
        let io = self.file_word(from);
        let i = self.k(Ty::I64, index);
        let cb = self.cb.call;
        let s2 = self.call(cb, &[String::from("%ctx"), i, io]);
        self.stmt(&format!("llvm.br {join}({s2} : i64)"));
        self.vals += 1;
        let s = format!("%v{}", self.vals);
        let _ = writeln!(self.out, "  {join}({s}: i64):");
        s
    }

    /// The whole module: `@wasm`, and `@osr` when there are loops.
    fn module(mut self) -> Lowering<String> {
        let len = self.f.code.insns.len();
        // The body first: it decides which slots there are.
        for pc in 0..len {
            if !self.start[pc] {
                continue;
            }
            let _ = writeln!(self.out, "  ^b{pc}:");
            let Some(st) = self.entry[pc].clone() else {
                self.stmt("llvm.unreachable");
                continue;
            };
            self.st = st;
            self.conds = vec![None; self.n];
            self.checked.clear();
            let mut p = pc;
            loop {
                self.op(p)?;
                let op = self.insn(p).op();
                let ends = !op.is_some_and(falls) || !targets(self.f, p).is_empty() || op == Some(Op::JumpTable32);
                if ends {
                    break;
                }
                p += 1;
                if p >= len {
                    self.trap(0);
                    break;
                }
                if self.start[p] {
                    self.goto(p);
                    break;
                }
            }
        }
        let mut body = core::mem::take(&mut self.out);
        let call = self.call_entry();
        let osr = if self.headers.is_empty() { None } else { Some(self.osr_entry()) };
        // The trap blocks, once the entries have added theirs.
        for code in self.traps.clone() {
            let _ = writeln!(self.out, "  ^trap{code}:");
            let c = self.k(Ty::I64, code);
            self.ctx_store(WasmCtx::TRAP, &c);
            let s = self.k(Ty::I64, WasmCtx::TRAPPED);
            self.ctx_store(WasmCtx::STATUS, &s);
            self.stmt(&format!("llvm.return {s} : i64"));
        }
        body.push_str(&core::mem::take(&mut self.out));
        let mut out = String::from("module {\n");
        out.push_str(&self.function("wasm", &call, &body));
        if let Some(osr) = osr {
            out.push_str(&self.function("osr", &osr, &body));
        }
        out.push_str("}\n");
        Ok(out)
    }

    /// The entry of a call: memory, then the parameters, from `%p…` and `io`.
    fn call_entry(&mut self) -> String {
        self.reload_memory();
        self.st = vec![State::Unset; self.n];
        let params = usize::try_from(self.f.params).unwrap_or(0);
        for r in 0..self.n {
            if r < params {
                let v = if r < WasmCtx::PARAMS {
                    format!("%p{r}")
                } else {
                    let p = self.at("%io", i64::try_from(r * 8).unwrap_or(0));
                    self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"))
                };
                let want = self.preferred(r);
                self.write(u16::try_from(r).unwrap_or(0), &v, Ty::I64, want);
            } else {
                self.st[r] = State::Const(0);
            }
        }
        self.goto(0);
        core::mem::take(&mut self.out)
    }

    /// The entry of OSR: memory, then every register from `io`, at the header `WasmCtx::osr` names.
    fn osr_entry(&mut self) -> String {
        self.reload_memory();
        let osr = self.ctx_load(WasmCtx::OSR);
        for h in self.headers.clone() {
            let Some(want) = self.entry[h].clone() else { continue };
            let k = self.k(Ty::I64, u64::try_from(h).unwrap_or(0));
            let c = self.icmp("eq", &osr, &k, Ty::I64);
            let (go, next) = (self.label(), self.label());
            self.stmt(&format!("llvm.cond_br {c}, {go}, {next}"));
            self.block(&go);
            self.st = want.clone();
            for (r, s) in want.iter().enumerate() {
                if let State::Is(ty) = *s {
                    let p = self.at("%io", i64::try_from(r * 8).unwrap_or(0));
                    let v = self.val(&format!("llvm.load {p} : !llvm.ptr -> i64"));
                    self.write(u16::try_from(r).unwrap_or(0), &v, Ty::I64, ty);
                }
            }
            self.stmt(&format!("llvm.br ^b{h}"));
            self.block(&next);
        }
        self.trap(WasmCtx::UNSUPPORTED);
        core::mem::take(&mut self.out)
    }

    /// `@name`: the slots (each starting at zero, so no path reads one unset), then `entry`, then `body`.
    fn function(&mut self, name: &str, entry: &str, body: &str) -> String {
        let params: Vec<String> = (0..WasmCtx::PARAMS).map(|i| format!("%p{i}: i64")).collect();
        let _ = writeln!(self.out, "  llvm.func @{name}(%ctx: i64, %io: i64, {}) -> i64 {{", params.join(", "));
        let one = self.k(Ty::I64, 1);
        for (r, ty) in self.slots.clone() {
            let s = format!("%s{r}{}", ty.llvm());
            let _ = writeln!(self.out, "    {s} = llvm.alloca {one} x {} : (i64) -> !llvm.ptr", ty.llvm());
            let z = self.k(ty, 0);
            self.stmt(&format!("llvm.store {z}, {s} : {}, !llvm.ptr", ty.llvm()));
        }
        let words = self.k(Ty::I64, u64::try_from(self.n.max(1) + 2).unwrap_or(2));
        let _ = writeln!(self.out, "    %fileptr = llvm.alloca {words} x i64 : (i64) -> !llvm.ptr");
        let _ = writeln!(self.out, "    %file = llvm.ptrtoint %fileptr : !llvm.ptr to i64");
        let mut pseudo = vec![String::from(Self::MEM_BASE), String::from(Self::MEM_LEN)];
        pseudo.extend(self.cells.iter().map(|&g| Self::cell(g)));
        for m in pseudo {
            let _ = writeln!(self.out, "    {m} = llvm.alloca {one} x i64 : (i64) -> !llvm.ptr");
        }
        for g in self.cells.clone() {
            let ty = self.numeric(g).unwrap_or(Ty::I64).llvm();
            let _ = writeln!(self.out, "    {} = llvm.alloca {one} x {ty} : (i64) -> !llvm.ptr", Self::cached(g));
        }
        self.out.push_str(entry);
        self.out.push_str(body);
        self.out.push_str("  }\n");
        core::mem::take(&mut self.out)
    }
}

struct Code(Arena);

unsafe impl Send for Code {}

unsafe impl Sync for Code {}

/// mliruno's backend, used by one compilation at a time.
struct Shared(AtomicRefCell<NativeBackend>);

// SAFETY: the backend is only reached through the `AtomicRefCell`, so by one thread at a time.
unsafe impl Send for Shared {}

unsafe impl Sync for Shared {}

pub struct WasmJit {
    threshold: u32,
    backend: OnceBox<Option<Shared>>,
    code: AtomicRefCell<Code>,
    log: bool,
}

impl WasmJit {
    pub const THRESHOLD: u32 = 16;

    fn backend(&self) -> Option<&Shared> {
        self.backend.get_or_init(|| NativeBackend::host().map(|b| Shared(AtomicRefCell::new(b)))).as_ref()
    }

    pub fn ready(&self) -> bool {
        self.backend().is_some()
    }
}

impl Default for WasmJit {
    fn default() -> Self {
        Self::from(Self::THRESHOLD)
    }
}

impl From<u32> for WasmJit {
    fn from(threshold: u32) -> Self {
        Self { threshold, backend: OnceBox::default(), code: AtomicRefCell::new(Code(Arena::default())), log: std::env::var_os("J8_WASM_JIT_LOG").is_some() }
    }
}

impl WasmTier for WasmJit {
    fn threshold(&self) -> u32 {
        self.threshold
    }

    fn compile(&self, f: &WasmJitFunction<'_>) -> Option<WasmMachine> {
        let text = match Lower::new(f).and_then(Lower::module) {
            Ok(t) => t,
            Err(Refused(why)) => {
                if self.log {
                    std::eprintln!("j8jit: wasm function refused: {why}");
                }
                return None;
            }
        };
        let shared = self.backend()?;
        let compiled = shared.0.try_borrow_mut()?.compile(&text);
        let natives = match compiled {
            Ok(n) => n,
            Err(e) => {
                if self.log {
                    let listing: Vec<String> = f.code.insns.iter().enumerate().map(|(pc, w)| format!("{pc}: {:?} d{} a{} b{}", w.op(), w.d(), w.a(), w.b())).collect();
                    std::eprintln!("j8jit: wasm function did not compile: {e}\n{}\n{text}", listing.join("\n"));
                }
                return None;
            }
        };
        let mut entries = Vec::new();
        for n in &natives {
            if !n.symbols.is_empty() {
                if self.log {
                    std::eprintln!("j8jit: wasm function refers to symbols {:?}", n.symbols);
                }
                return None;
            }
            let addr = self.code.try_borrow_mut()?.0.place(&n.bytes, |_, _| {})?;
            entries.push(u64::try_from(addr).ok()?);
        }
        let call = *entries.first()?;
        Some(WasmMachine { call, osr: entries.get(1).copied().unwrap_or(call) })
    }
}
