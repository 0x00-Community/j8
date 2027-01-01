//! The common case of the common instructions: numbers in registers, memory 0, jumps, and calls and returns within an instance. One loop runs them over the
//! frame on top, with where it is in locals of its own. Whatever else there is, a trap among it, is for `WasmStore::run`, which has the one full
//! implementation: the loop leaves at that instruction with nothing of it done.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr::NonNull;
use core::sync::atomic::Ordering;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op, WasmMemArg, WasmValType};
use j8framework::GcSlot;

use super::entity::{Code, WasmInstance};
use super::{Activation, MAX_DEPTH, WasmScalar, WasmStore};
use crate::Compiled;

/// Calls the macro `$then` with every instruction that only computes, every load (the number it reads, its type with the sign it is given, and the bits of
/// that), and every store with the number it writes.
macro_rules! with_ops {
    ($then:ident) => {
        $then! {
            [
                RefIsNull RefAsNonNull Add32 Sub32 Mul32 DivS DivU RemU RemS And32 Or32 Xor32 Shl32 Sar32 Shr32 Rotl Rotr Clz Ctz Popcnt Eqz Seq32 Sne32 Slt32
                SltU Sgt32 SgtU Sle32 SleU Sge32 SgeU Add64 Sub64 Mul64 DivS64 DivU64 RemU64 RemS64 And64 Or64 Xor64 Shl64 Sar64 Shr64 Rotl64 Rotr64 Clz64
                Ctz64 Popcnt64 Eqz64 Seq64 RefEq Sne64 Slt64 SltU64 Sgt64 SgtU64 Sle64 SleU64 Sge64 SgeU64 F32Eq F32Ne F32Lt F32Gt F32Le F32Ge FEq FNe FLt
                FGt FLe FGe F32Abs F32Neg F32Ceil F32Floor F32Trunc F32Nearest F32Sqrt F32Add F32Sub F32Mul F32Div F32Min F32Max F32CopySign FAbs FNeg FCeil
                FFloor FTrunc FNearest FSqrt FAdd FSub FMul FDiv FMin FMax FCopySign WrapI64 I32SConvertF32 I32UConvertF32 I32SConvertF64 I32UConvertF64
                I64SConvertF32 I64UConvertF32 I64SConvertF64 I64UConvertF64 I32SConvertSatF32 I32UConvertSatF32 I32SConvertSatF64 I32UConvertSatF64
                I64SConvertSatF32 I64UConvertSatF32 I64SConvertSatF64 I64UConvertSatF64 ExtendI32S ExtendI32U F32SConvertI32 F32UConvertI32 F32SConvertI64
                F32UConvertI64 F32ConvertF64 F64SConvertI32 F64UConvertI32 F64SConvertI64 F64UConvertI64 F64ConvertF32 I32ReinterpretF32 F32ReinterpretI32
                I64ReinterpretF64 F64ReinterpretI64 Sext8 Sext16 Sext8To64 Sext16To64 Sext32To64
            ]
            [
                I32Load u32 u32 u32, I64Load u64 u64 u64, F32Load u32 u32 u32, F64Load u64 u64 u64, I32Load8S i8 i32 u32, I32Load8U u8 u32 u32,
                I32Load16S i16 i32 u32, I32Load16U u16 u32 u32, I64Load8S i8 i64 u64, I64Load8U u8 u64 u64, I64Load16S i16 i64 u64,
                I64Load16U u16 u64 u64, I64Load32S i32 i64 u64, I64Load32U u32 u64 u64
            ]
            [
                I32Store u32, I64Store u64, F32Store u32, F64Store u64, I32Store8 u8, I32Store16 u16, I64Store8 u8, I64Store16 u16, I64Store32 u32
            ]
        }
    };
}

/// The codes of the instructions, to match one against.
#[expect(non_upper_case_globals, reason = "named as the operations are")]
mod code {
    use super::Op;

    macro_rules! codes {
        ($($op:ident)*) => { $(pub(super) const $op: u16 = Op::$op.code();)* };
    }
    macro_rules! all {
        ([$($op:ident)*] [$($load:ident $from:ident $to:ident $bits:ident),*] [$($store:ident $of:ident),*]) => { codes! { $($op)* $($load)* $($store)* } };
    }
    with_ops!(all);
    codes! {
        Mov Select LoadInt32 LoadInt64 LoadBits RefNull GlobalGet GlobalSet Jump JumpLong JumpIfZero JumpIfNonZero BrOnNull BrOnNonNull JumpTable32 ReturnN
        CallFunction MemLoad MemStore
    }
}

/// Whether the loop can run `insns`: the instructions it takes name only registers below `registers`, jumps land in the code, and it does not run off its
/// end.
pub(super) fn runs(insns: &[Insn], registers: usize) -> bool {
    let fits = |(at, &w): (usize, &Insn)| {
        let Some(op) = w.op() else { return false };
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let lands = |off: i32| at.checked_add_signed(off as isize).is_some_and(|to| to < insns.len());
        match op {
            Op::ReturnN | Op::CallFunction => usize::from(if op == Op::ReturnN { w.a() } else { w.b() }) + usize::from(if op == Op::ReturnN { w.b() } else { w.a() }) <= registers,
            Op::Jump => lands(w.off().into()),
            Op::JumpLong => lands(w.imm32().cast_signed()),
            _ if op.spec().fmt() == Fmt::B => a < registers && (op.spec().args()[2] != Arg::Off || lands(w.off().into())),
            _ => op.spec().args().into_iter().zip([d, a, b]).all(|(arg, r)| arg != Arg::Reg || r < registers),
        }
    };
    let ends = |w: &Insn| matches!(w.op(), Some(Op::Jump | Op::JumpLong | Op::ReturnN | Op::Unreachable | Op::ReturnCall | Op::ReturnCallIndirect | Op::ReturnCallRef | Op::ThrowTag | Op::ThrowRef));
    insns.last().is_some_and(ends) && insns.iter().enumerate().all(fits)
}

/// Where the frame on top is.
struct At<'scope> {
    /// The frame holds it.
    code: *const Code,
    instance: &'scope WasmInstance<'scope>,
    insns: *const Insn,
    regs: *mut u64,
    /// The next instruction.
    pc: usize,
    /// The first instruction not charged yet.
    from: usize,
}

/// Memory 0: where it is, how long, and which bits of an index count.
#[derive(Clone, Copy)]
struct Bytes {
    base: *mut u8,
    len: u64,
    mask: u64,
}

impl Bytes {
    /// The place of `size` bytes at `index + offset`, when they are in it.
    #[inline]
    fn at(self, index: u64, offset: u64, size: usize) -> Option<*mut u8> {
        let at = (index & self.mask).saturating_add(offset);
        // SAFETY: it is in the memory
        (at.saturating_add(size as u64) <= self.len).then(|| unsafe { self.base.add(usize::try_from(at).unwrap_or(usize::MAX)) })
    }
}

impl<'scope> WasmStore<'_, 'scope> {
    /// How many more rounds its loops make before the tier is asked for the machine code of `code`.
    fn patience(&self, code: &Code) -> u32 {
        /// While it is being compiled.
        const LATER: u32 = 64;
        let Some(tier) = self.tier.filter(|_| !self.ctx.deep()) else { return u32::MAX };
        match code.looped.get() {
            Compiled::Never => u32::MAX,
            Compiled::Ready(_) => 0,
            Compiled::Later => tier.threshold().checked_sub(code.loops.load(Ordering::Relaxed)).unwrap_or(LATER),
        }
    }

    /// Whether a call of `code` is for the interpreter; counts it when the tier may be asked for its machine code once there were more.
    fn stays(&self, code: &Code) -> bool {
        let Some(tier) = self.tier.filter(|_| !self.ctx.deep()) else { return true };
        match code.called.get() {
            Compiled::Never => true,
            Compiled::Ready(_) => false,
            Compiled::Later => code.calls.load(Ordering::Relaxed) < tier.threshold() && code.calls.fetch_add(1, Ordering::Relaxed) < tier.threshold(),
        }
    }

    /// The frame on top; `None` when the loop cannot run its code.
    fn top(&mut self, frames: &[Activation<'scope>]) -> Option<At<'scope>> {
        let f = frames.last()?;
        let registers = f.code.registers as usize;
        if !f.code.quick || self.stack.len() < f.fp + registers {
            return None;
        }
        let regs = self.stack[f.fp..].as_mut_ptr();
        Some(At { code: Arc::as_ptr(&f.code), instance: f.instance, insns: f.code.code.insns.as_ptr(), regs, pc: f.pc, from: f.pc })
    }

    fn memory(instance: &WasmInstance<'scope>) -> Bytes {
        instance.memories.first().and_then(GcSlot::get).map_or(Bytes { base: NonNull::dangling().as_ptr(), len: 0, mask: 0 }, |m| {
            let (m, data) = (m.get(), m.get().data());
            Bytes { base: data.as_mut_ptr(), len: data.len() as u64, mask: m.index(u64::MAX) }
        })
    }

    /// Runs `frames` up to the first instruction that is not its own, which is the next of the frame on top.
    #[expect(
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_lossless,
        clippy::cast_sign_loss,
        reason = "the interpreter loop: one arm per instruction, which takes the bits its numbers have"
    )]
    pub(super) fn quick(&mut self, frames: &mut Vec<Activation<'scope>>) {
        let Some(mut at) = self.top(frames) else { return };
        let mem = Self::memory(at.instance);
        // SAFETY: the frame on top keeps its code
        let mut rounds = self.patience(unsafe { &*at.code });
        loop {
            // SAFETY: `runs` holds for the code: every register an arm below names is below the frame's number of them, which the stack has room for, and
            // every next instruction is one of the code. The frame on top keeps the code.
            let (w, code) = unsafe { (*at.insns.add(at.pc), &*at.code) };
            macro_rules! get {
                ($r:ident) => {
                    // SAFETY: as above
                    unsafe { *at.regs.add(usize::from(w.$r())) }
                };
            }
            macro_rules! set {
                ($r:ident, $v:expr) => {{
                    let v: u64 = $v;
                    // SAFETY: as above
                    unsafe { *at.regs.add(usize::from(w.$r())) = v };
                }};
            }
            macro_rules! constant {
                ($i:expr, $what:pat => $then:expr) => {
                    match code.code.constants.get($i) {
                        Some($what) => $then,
                        _ => break,
                    }
                };
            }
            macro_rules! load {
                ($offset:expr, $from:ident $to:ident $bits:ident) => {{
                    let Some(p) = mem.at(get!(a), $offset, size_of::<$from>()) else { break };
                    // SAFETY: that many bytes of the memory are there
                    let v = <$from>::from_le(unsafe { p.cast::<$from>().read_unaligned() });
                    set!(d, v as $to as $bits as u64);
                }};
            }
            macro_rules! store {
                ($offset:expr, $of:ident) => {{
                    let Some(p) = mem.at(get!(a), $offset, size_of::<$of>()) else { break };
                    let v = (get!(d) as $of).to_le();
                    // SAFETY: as above
                    unsafe { p.cast::<$of>().write_unaligned(v) };
                }};
            }
            macro_rules! vector {
                () => {{
                    // SAFETY: the frame's registers, which nothing else has now
                    let regs = unsafe { core::slice::from_raw_parts_mut(at.regs, code.registers as usize) };
                    let Some(Ok(())) = Self::vector_at(regs, at.instance, code, at.pc) else { break };
                }};
            }
            // Goes back only while nothing is due.
            macro_rules! jump {
                ($off:expr) => {{
                    let off: i32 = $off;
                    if off <= 0 {
                        if rounds == 0 || self.ctx.is_spent_by(at.pc + 1 - at.from) {
                            break;
                        }
                        rounds -= 1;
                        if self.tier.is_some() {
                            code.loops.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    self.ctx.work(at.pc + 1 - at.from);
                    at.pc = at.pc.wrapping_add_signed(off as isize);
                    at.from = at.pc;
                    continue;
                }};
            }
            macro_rules! arms {
                ([$($op:ident)*] [$($load:ident $from:ident $to:ident $bits:ident),*] [$($store:ident $of:ident),*]) => {
                    match w.code() {
                        $(code::$op => match WasmScalar::eval(Op::$op, get!(a), get!(b)) {
                            Ok(Some(v)) => set!(d, v),
                            _ => break,
                        },)*
                        $(code::$load => load!(w.b().into(), $from $to $bits),)*
                        $(code::$store => store!(w.b().into(), $of),)*
                        code::MemLoad => constant!(usize::from(w.b()), &Constant::MemArg(WasmMemArg { op, memory: 0, offset, .. }) => match op {
                            $(Op::$load => load!(offset, $from $to $bits),)*
                            _ => vector!(),
                        }),
                        code::MemStore => constant!(usize::from(w.b()), &Constant::MemArg(WasmMemArg { op, memory: 0, offset, .. }) => match op {
                            $(Op::$store => store!(offset, $of),)*
                            _ => vector!(),
                        }),
                        code::Mov => set!(d, get!(a)),
                        code::Select => set!(d, if get!(d) as u32 == 0 { get!(b) } else { get!(a) }),
                        code::LoadInt32 => set!(d, w.imm32().into()),
                        code::LoadInt64 => set!(d, i64::from(w.imm32().cast_signed()).cast_unsigned()),
                        code::LoadBits => constant!(w.imm32() as usize, &Constant::Bits(v) => set!(d, v)),
                        code::RefNull => set!(d, 0),
                        code::GlobalGet => {
                            let g = at.instance.global(w.imm32());
                            if matches!(g.ty.content, WasmValType::V128 | WasmValType::Ref(_)) {
                                break;
                            }
                            set!(d, g.value.get());
                        }
                        code::GlobalSet => {
                            let g = at.instance.global(w.imm32());
                            if matches!(g.ty.content, WasmValType::V128 | WasmValType::Ref(_)) {
                                break;
                            }
                            g.value.set(get!(d));
                        }
                        code::Jump => jump!(w.off().into()),
                        code::JumpLong => jump!(w.imm32().cast_signed()),
                        code::JumpIfZero => if get!(a) as u32 == 0 { jump!(w.off().into()) },
                        code::JumpIfNonZero => if get!(a) as u32 != 0 { jump!(w.off().into()) },
                        code::BrOnNull => if get!(a) == 0 { jump!(w.off().into()) },
                        code::BrOnNonNull => if get!(a) != 0 { jump!(w.off().into()) },
                        code::JumpTable32 => constant!(usize::from(w.b()), Constant::JumpTable(cases) => {
                            if let Some(&off) = cases.get(get!(a) as u32 as usize).filter(|&&off| off != u32::MAX) {
                                if at.pc + off as usize >= code.code.insns.len() {
                                    break;
                                }
                                jump!(off.cast_signed());
                            }
                        }),
                        code::CallFunction => {
                            let Some(callee) = at.instance.module.defined(w.d().into()) else { break };
                            let done = at.pc + 1 - at.from;
                            let Some(f) = frames.last_mut() else { break };
                            let (fp, params, registers) = (f.fp + usize::from(w.b()), usize::from(callee.code.params), callee.registers as usize);
                            if !callee.quick || params > registers || self.ctx.is_spent_by(done) || self.stack.len() < fp + registers || frames.len() >= MAX_DEPTH || !self.stays(callee) {
                                break;
                            }
                            let Some(f) = frames.last_mut() else { break };
                            f.pc = at.pc + 1;
                            self.ctx.work(done);
                            self.stack[fp + params..fp + registers].fill(0);
                            frames.push(Activation { instance: at.instance, code: Arc::clone(callee), fp, pc: 0 });
                            let Some(to) = self.top(frames) else { return };
                            at = to;
                            rounds = self.patience(unsafe { &*at.code });
                            continue;
                        }
                        code::ReturnN => {
                            let [.., caller, f] = frames.as_slice() else { break };
                            // Its memory and globals are the same
                            if !core::ptr::eq(caller.instance, at.instance) || !caller.code.quick {
                                break;
                            }
                            let (from, n) = (f.fp + usize::from(w.a()), usize::from(w.b()));
                            self.ctx.work(at.pc + 1 - at.from);
                            self.stack.copy_within(from..from + n, f.fp);
                            frames.pop();
                            let Some(to) = self.top(frames) else { return };
                            at = to;
                            rounds = self.patience(unsafe { &*at.code });
                            continue;
                        }
                        _ => vector!(),
                    }
                };
            }
            with_ops!(arms);
            at.pc += 1;
        }
        self.ctx.work(at.pc - at.from);
        if let Some(f) = frames.last_mut() {
            f.pc = at.pc;
        }
    }
}
