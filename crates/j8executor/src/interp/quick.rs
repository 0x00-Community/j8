//! Quick handlers: the common case of an operation (numbers, plain values, a branch) without a call, a frame access or
//! a check of what preparing the code has settled. Anything else jumps to the operation's [`handler`], which has the
//! one full implementation. Only code whose operands [`fits`] accepted gets them, and only with tail calls: they never
//! return, so nothing keeps the frame's `pc` for them.

use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, Insn, Op};
use j8framework::{BinaryOp, CompareOp, Error, Numbers, Scope, Value, ValueKind};

use super::{Handler, Step, handler};
use crate::{Budget, ExecutionData, Executor, Flow, Loaded, State, ic};

/// Whether every register `w` names is below `registers` and its branch lands in the code, whose steps are `at`
/// (this one) of `len` and one more for the end.
pub(super) fn fits(w: Insn, at: usize, len: usize, registers: usize) -> bool {
    let Some(op) = w.op() else { return false };
    let [p, q, r] = op.spec().args();
    let branch = op.spec().fmt() == Fmt::B;
    let fields = if branch { [(p, w.a()), (q, w.b()), (r, w.d())] } else { [(p, w.d()), (q, w.a()), (r, w.b())] };
    let off = if branch { isize::from(w.off()) } else { w.imm32().cast_signed() as isize };
    fields.iter().all(|&(arg, field)| match arg {
        Arg::Reg => usize::from(field) < registers,
        Arg::Off => at.checked_add_signed(off).is_some_and(|to| to <= len),
        _ => true,
    })
}

/// The quick handler of `op`, if it has one; `record`: a tier reads the type histories.
pub(super) fn of(op: Op, record: bool) -> Option<Handler> {
    if record { pick::<true>(op) } else { pick::<false>(op) }
}

fn pick<const RECORD: bool>(op: Op) -> Option<Handler> {
    let h: Handler = match op {
        Op::Mov => quick::<{ Op::Mov.code() }, RECORD>,
        Op::LoadInt => quick::<{ Op::LoadInt.code() }, RECORD>,
        Op::LoadConst => quick::<{ Op::LoadConst.code() }, RECORD>,
        Op::LoadUndefined => quick::<{ Op::LoadUndefined.code() }, RECORD>,
        Op::LoadNull => quick::<{ Op::LoadNull.code() }, RECORD>,
        Op::LoadTrue => quick::<{ Op::LoadTrue.code() }, RECORD>,
        Op::LoadFalse => quick::<{ Op::LoadFalse.code() }, RECORD>,
        Op::LoadHole => quick::<{ Op::LoadHole.code() }, RECORD>,
        Op::Add => quick::<{ Op::Add.code() }, RECORD>,
        Op::Sub => quick::<{ Op::Sub.code() }, RECORD>,
        Op::Mul => quick::<{ Op::Mul.code() }, RECORD>,
        Op::Div => quick::<{ Op::Div.code() }, RECORD>,
        Op::Mod => quick::<{ Op::Mod.code() }, RECORD>,
        Op::And => quick::<{ Op::And.code() }, RECORD>,
        Op::Or => quick::<{ Op::Or.code() }, RECORD>,
        Op::Xor => quick::<{ Op::Xor.code() }, RECORD>,
        Op::Shl => quick::<{ Op::Shl.code() }, RECORD>,
        Op::Sar => quick::<{ Op::Sar.code() }, RECORD>,
        Op::Shr => quick::<{ Op::Shr.code() }, RECORD>,
        Op::AddImm => quick::<{ Op::AddImm.code() }, RECORD>,
        Op::AndImm => quick::<{ Op::AndImm.code() }, RECORD>,
        Op::OrImm => quick::<{ Op::OrImm.code() }, RECORD>,
        Op::XorImm => quick::<{ Op::XorImm.code() }, RECORD>,
        Op::ShlImm => quick::<{ Op::ShlImm.code() }, RECORD>,
        Op::SarImm => quick::<{ Op::SarImm.code() }, RECORD>,
        Op::ShrImm => quick::<{ Op::ShrImm.code() }, RECORD>,
        Op::Neg => quick::<{ Op::Neg.code() }, RECORD>,
        Op::Seq => quick::<{ Op::Seq.code() }, RECORD>,
        Op::Sne => quick::<{ Op::Sne.code() }, RECORD>,
        Op::Slt => quick::<{ Op::Slt.code() }, RECORD>,
        Op::Sle => quick::<{ Op::Sle.code() }, RECORD>,
        Op::Sgt => quick::<{ Op::Sgt.code() }, RECORD>,
        Op::Sge => quick::<{ Op::Sge.code() }, RECORD>,
        Op::Jump => quick::<{ Op::Jump.code() }, RECORD>,
        Op::JumpLong => quick::<{ Op::JumpLong.code() }, RECORD>,
        Op::JumpLoop => quick::<{ Op::JumpLoop.code() }, RECORD>,
        Op::LoopInc => quick::<{ Op::LoopInc.code() }, RECORD>,
        Op::JumpIfEq => quick::<{ Op::JumpIfEq.code() }, RECORD>,
        Op::JumpIfNe => quick::<{ Op::JumpIfNe.code() }, RECORD>,
        Op::JumpIfLt => quick::<{ Op::JumpIfLt.code() }, RECORD>,
        Op::JumpIfLe => quick::<{ Op::JumpIfLe.code() }, RECORD>,
        Op::JumpIfGt => quick::<{ Op::JumpIfGt.code() }, RECORD>,
        Op::JumpIfGe => quick::<{ Op::JumpIfGe.code() }, RECORD>,
        Op::JumpIfNotLt => quick::<{ Op::JumpIfNotLt.code() }, RECORD>,
        Op::JumpIfNotLe => quick::<{ Op::JumpIfNotLe.code() }, RECORD>,
        Op::JumpIfNotGt => quick::<{ Op::JumpIfNotGt.code() }, RECORD>,
        Op::JumpIfNotGe => quick::<{ Op::JumpIfNotGe.code() }, RECORD>,
        Op::JumpIfEqImm => quick::<{ Op::JumpIfEqImm.code() }, RECORD>,
        Op::JumpIfNeImm => quick::<{ Op::JumpIfNeImm.code() }, RECORD>,
        Op::JumpIfLtImm => quick::<{ Op::JumpIfLtImm.code() }, RECORD>,
        Op::JumpIfLeImm => quick::<{ Op::JumpIfLeImm.code() }, RECORD>,
        Op::JumpIfGtImm => quick::<{ Op::JumpIfGtImm.code() }, RECORD>,
        Op::JumpIfGeImm => quick::<{ Op::JumpIfGeImm.code() }, RECORD>,
        Op::JumpIfNotLtImm => quick::<{ Op::JumpIfNotLtImm.code() }, RECORD>,
        Op::JumpIfNotLeImm => quick::<{ Op::JumpIfNotLeImm.code() }, RECORD>,
        Op::JumpIfNotGtImm => quick::<{ Op::JumpIfNotGtImm.code() }, RECORD>,
        Op::JumpIfNotGeImm => quick::<{ Op::JumpIfNotGeImm.code() }, RECORD>,
        Op::JumpIfTrue => quick::<{ Op::JumpIfTrue.code() }, RECORD>,
        Op::JumpIfFalse => quick::<{ Op::JumpIfFalse.code() }, RECORD>,
        Op::JumpIfUndefined => quick::<{ Op::JumpIfUndefined.code() }, RECORD>,
        Op::JumpIfNotUndefined => quick::<{ Op::JumpIfNotUndefined.code() }, RECORD>,
        Op::JumpIfNull => quick::<{ Op::JumpIfNull.code() }, RECORD>,
        Op::JumpIfNotNull => quick::<{ Op::JumpIfNotNull.code() }, RECORD>,
        Op::JumpIfNullish => quick::<{ Op::JumpIfNullish.code() }, RECORD>,
        Op::JumpIfNotNullish => quick::<{ Op::JumpIfNotNullish.code() }, RECORD>,
        Op::LogicalNot => quick::<{ Op::LogicalNot.code() }, RECORD>,
        Op::ToNumber => quick::<{ Op::ToNumber.code() }, RECORD>,
        Op::ToNumeric => quick::<{ Op::ToNumeric.code() }, RECORD>,
        Op::CheckHole => quick::<{ Op::CheckHole.code() }, RECORD>,
        Op::ContextOf => quick::<{ Op::ContextOf.code() }, RECORD>,
        Op::ContextUp => quick::<{ Op::ContextUp.code() }, RECORD>,
        Op::LoadContext => quick::<{ Op::LoadContext.code() }, RECORD>,
        _ => return None,
    };
    Some(h)
}

/// Runs the instruction at `pc` in its common case and jumps to the next one, else to the operation's [`handler`].
fn quick<'scope, const OP: u16, const RECORD: bool>(
    exe: &Executor<'_>,
    a: &mut Scope<'scope, '_>,
    st: &mut State<'scope>,
    loaded: &Loaded,
    prepared: &ExecutionData,
    pc: *const Step,
    budget: &mut Budget<'_>,
    regs: *mut Value<'scope>,
) -> Result<Flow<'scope>, Error> {
    // SAFETY: `pc` is a step of `prepared` whose operands `fits` accepted: the registers are in the running frame's
    // window at `regs`, and the next step or the branch's target is a step too, at worst the last, which ends the code
    unsafe {
        if let Some(by) = common::<OP, RECORD>(exe, loaded, prepared, pc, budget, regs) {
            let pc = pc.offset(by);
            budget.tick -= 1;
            let h = (*pc).handler.get();
            become h(exe, a, st, loaded, prepared, pc, budget, regs)
        }
    }
    become handler::<OP, RECORD>(exe, a, st, loaded, prepared, pc, budget, regs)
}

/// Runs the instruction in its common case: how many steps to go on by, or `None` with nothing changed.
///
/// # Safety
/// As in [`quick`].
#[expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each")]
#[inline(always)]
unsafe fn common<'scope, const OP: u16, const RECORD: bool>(
    exe: &Executor<'_>,
    loaded: &Loaded,
    prepared: &ExecutionData,
    pc: *const Step,
    budget: &Budget<'_>,
    regs: *mut Value<'scope>,
) -> Option<isize> {
    let w = unsafe { (*pc).insn };
    let get = |r: u16| unsafe { *regs.add(usize::from(r)) };
    let set = |r: u16, v: Value<'scope>| unsafe { *regs.add(usize::from(r)) = v };
    let at = || unsafe { pc.offset_from_unsigned(prepared.steps.as_ptr()) };
    let feedback = || prepared.feedback.get(at()).map(|&i| i as usize);
    let (branchy, history) = const {
        let spec = Executor::op_of(OP).spec();
        (matches!(spec.fmt(), Fmt::B), RECORD && matches!(spec.feedback(), FeedbackKind::TypeHistory))
    };
    let types = if history {
        let t = prepared.types.get(feedback()?)?;
        if t.settled() {
            // The operation's own handler sees to it
            return None;
        }
        Some(t)
    } else {
        None
    };

    let number = |r: u16| get(r).as_number();
    let imm = f64::from(w.imm16());
    let arith = |op: BinaryOp, x: f64, y: f64| {
        let v = Value::Number(op.numbers(x, y));
        if let Some(t) = types {
            t.record_result(ic::TypeHistory::of(Value::Number(x)) | y_type::<OP>(y), v);
        }
        set(w.d(), v);
        1
    };
    // The outcome of a comparison, into `d` or as a branch
    let test = |seen: u8, holds: bool| {
        if let Some(t) = types {
            t.record(if branchy { seen } else { seen | ic::TypeHistory::OTHER });
        }
        if !branchy {
            set(w.d(), Value::Bool(holds));
            1
        } else if holds {
            isize::from(w.off())
        } else {
            1
        }
    };
    let compare = |op: CompareOp, want: bool, x: f64, y: f64| test(if history { ic::TypeHistory::of(Value::Number(x)) | y_type::<OP>(y) } else { 0 }, op.numbers(x, y) == want);
    let equal = |want: bool| {
        let (x, y) = (get(w.a()), get(w.b()));
        if let (Some(x), Some(y)) = (x.as_number(), y.as_number()) {
            return Some(compare(CompareOp::StrictEq, want, x, y));
        }
        let plain = |v: Value<'_>| matches!(v.kind(), ValueKind::Undefined | ValueKind::Null | ValueKind::Bool(_));
        if !plain(x) && !plain(y) || matches!(x.kind(), ValueKind::Uninit) || matches!(y.kind(), ValueKind::Uninit) {
            return None;
        }
        let seen = if history { ic::TypeHistory::of(x) | ic::TypeHistory::of(y) } else { 0 };
        Some(test(seen, (x.bits() == y.bits()) == want))
    };
    // Whether a value is true, for those that need no look at the heap
    let truth = |v: Value<'_>| {
        if let Some(x) = v.as_number() {
            return Some(!(x == 0.0 || x.is_nan()));
        }
        match v.kind() {
            ValueKind::Bool(b) => Some(b),
            ValueKind::Undefined | ValueKind::Null => Some(false),
            ValueKind::Object(_) => Some(true),
            _ => None,
        }
    };
    let on_truth = |want: bool| {
        let v = get(w.a());
        let holds = truth(v)? == want;
        Some(test(if history { ic::TypeHistory::of(v) } else { 0 }, holds))
    };
    let on = |holds: bool| Some(if holds { isize::from(w.off()) } else { 1 });
    // The back edge of a loop, when neither a check nor the tier is due
    let back = || {
        let counter = prepared.loops.get(feedback()?)?;
        let n = counter.get().saturating_add(1);
        if exe.owed.get() != 0 || !budget.runs_on() || RECORD && n >= exe.warm {
            return None;
        }
        counter.set(n);
        Some(isize::from(w.off()))
    };

    Some(match const { Executor::op_of(OP) } {
        Op::Mov => {
            set(w.d(), get(w.a()));
            1
        }
        Op::LoadInt => {
            set(w.d(), Value::Number(f64::from(w.imm32().cast_signed())));
            1
        }
        Op::LoadConst => {
            let Some(Constant::Number(x)) = loaded.body().code.constants.get(w.imm32() as usize) else { return None };
            set(w.d(), Value::Number(*x));
            1
        }
        Op::LoadUndefined => {
            set(w.d(), Value::Undefined);
            1
        }
        Op::LoadNull => {
            set(w.d(), Value::Null);
            1
        }
        Op::LoadTrue => {
            set(w.d(), Value::Bool(true));
            1
        }
        Op::LoadFalse => {
            set(w.d(), Value::Bool(false));
            1
        }
        Op::LoadHole => {
            set(w.d(), Value::Uninit);
            1
        }
        Op::Add => arith(BinaryOp::Add, number(w.a())?, number(w.b())?),
        Op::Sub => arith(BinaryOp::Sub, number(w.a())?, number(w.b())?),
        Op::Mul => arith(BinaryOp::Mul, number(w.a())?, number(w.b())?),
        Op::Div => arith(BinaryOp::Div, number(w.a())?, number(w.b())?),
        Op::Mod => arith(BinaryOp::Rem, number(w.a())?, number(w.b())?),
        Op::And => arith(BinaryOp::BitAnd, number(w.a())?, number(w.b())?),
        Op::Or => arith(BinaryOp::BitOr, number(w.a())?, number(w.b())?),
        Op::Xor => arith(BinaryOp::BitXor, number(w.a())?, number(w.b())?),
        Op::Shl => arith(BinaryOp::Shl, number(w.a())?, number(w.b())?),
        Op::Sar => arith(BinaryOp::Shr, number(w.a())?, number(w.b())?),
        Op::Shr => arith(BinaryOp::UShr, number(w.a())?, number(w.b())?),
        Op::AddImm => arith(BinaryOp::Add, number(w.a())?, imm),
        Op::AndImm => arith(BinaryOp::BitAnd, number(w.a())?, imm),
        Op::OrImm => arith(BinaryOp::BitOr, number(w.a())?, imm),
        Op::XorImm => arith(BinaryOp::BitXor, number(w.a())?, imm),
        Op::ShlImm => arith(BinaryOp::Shl, number(w.a())?, imm),
        Op::SarImm => arith(BinaryOp::Shr, number(w.a())?, imm),
        Op::ShrImm => arith(BinaryOp::UShr, number(w.a())?, imm),
        Op::Neg => {
            let x = number(w.a())?;
            if let Some(t) = types {
                t.record_result(ic::TypeHistory::of(Value::Number(x)), Value::Number(-x));
            }
            set(w.d(), Value::Number(-x));
            1
        }
        Op::Seq | Op::JumpIfEq => equal(true)?,
        Op::Sne | Op::JumpIfNe => equal(false)?,
        Op::Slt | Op::JumpIfLt => compare(CompareOp::Lt, true, number(w.a())?, number(w.b())?),
        Op::Sle | Op::JumpIfLe => compare(CompareOp::Le, true, number(w.a())?, number(w.b())?),
        Op::Sgt | Op::JumpIfGt => compare(CompareOp::Gt, true, number(w.a())?, number(w.b())?),
        Op::Sge | Op::JumpIfGe => compare(CompareOp::Ge, true, number(w.a())?, number(w.b())?),
        Op::JumpIfNotLt => compare(CompareOp::Lt, false, number(w.a())?, number(w.b())?),
        Op::JumpIfNotLe => compare(CompareOp::Le, false, number(w.a())?, number(w.b())?),
        Op::JumpIfNotGt => compare(CompareOp::Gt, false, number(w.a())?, number(w.b())?),
        Op::JumpIfNotGe => compare(CompareOp::Ge, false, number(w.a())?, number(w.b())?),
        Op::JumpIfEqImm => compare(CompareOp::StrictEq, true, number(w.a())?, imm),
        Op::JumpIfNeImm => compare(CompareOp::StrictEq, false, number(w.a())?, imm),
        Op::JumpIfLtImm => compare(CompareOp::Lt, true, number(w.a())?, imm),
        Op::JumpIfLeImm => compare(CompareOp::Le, true, number(w.a())?, imm),
        Op::JumpIfGtImm => compare(CompareOp::Gt, true, number(w.a())?, imm),
        Op::JumpIfGeImm => compare(CompareOp::Ge, true, number(w.a())?, imm),
        Op::JumpIfNotLtImm => compare(CompareOp::Lt, false, number(w.a())?, imm),
        Op::JumpIfNotLeImm => compare(CompareOp::Le, false, number(w.a())?, imm),
        Op::JumpIfNotGtImm => compare(CompareOp::Gt, false, number(w.a())?, imm),
        Op::JumpIfNotGeImm => compare(CompareOp::Ge, false, number(w.a())?, imm),
        Op::Jump => isize::from(w.off()),
        Op::JumpLong => w.imm32().cast_signed() as isize,
        Op::JumpLoop => back()?,
        Op::LoopInc => {
            let (x, end) = (number(w.a())? + 1.0, number(w.b())?);
            // `a` may be `b`: the comparison reads both after the increment
            let more = x < if w.a() == w.b() { x } else { end };
            let by = if more { back()? } else { 1 };
            set(w.a(), Value::Number(x));
            by
        }
        Op::JumpIfTrue => on_truth(true)?,
        Op::JumpIfFalse | Op::LogicalNot => on_truth(false)?,
        Op::JumpIfUndefined => on(matches!(get(w.a()).kind(), ValueKind::Undefined))?,
        Op::JumpIfNotUndefined => on(!matches!(get(w.a()).kind(), ValueKind::Undefined))?,
        Op::JumpIfNull => on(matches!(get(w.a()).kind(), ValueKind::Null))?,
        Op::JumpIfNotNull => on(!matches!(get(w.a()).kind(), ValueKind::Null))?,
        Op::JumpIfNullish => on(get(w.a()).is_nullish())?,
        Op::JumpIfNotNullish => on(!get(w.a()).is_nullish())?,
        Op::ToNumber | Op::ToNumeric => {
            let v = Value::Number(number(w.a())?);
            if let Some(t) = types {
                t.record(ic::TypeHistory::of(v));
            }
            set(w.d(), v);
            1
        }
        Op::CheckHole => {
            if matches!(get(w.d()).kind(), ValueKind::Uninit) {
                return None;
            }
            1
        }
        Op::ContextOf => {
            let env = get(w.a()).as_object()?.closure()?.env?;
            set(w.d(), Value::context(env));
            1
        }
        Op::ContextUp => {
            let mut e = get(w.a()).as_context()?;
            for _ in 0..w.b() {
                e = e.parent?;
            }
            set(w.d(), Value::context(e));
            1
        }
        Op::LoadContext => {
            let e = get(w.a()).as_context()?;
            set(w.d(), e.load(Executor::env_index(w.b())));
            1
        }
        _ => return None,
    })
}

/// The type a history records for the second operand: nothing for an immediate, which is not a register.
#[inline]
fn y_type<const OP: u16>(y: f64) -> u8 {
    let register = const {
        let spec = Executor::op_of(OP).spec();
        let [_, q, r] = spec.args();
        matches!(if matches!(spec.fmt(), Fmt::B) { q } else { r }, Arg::Reg)
    };
    if register { ic::TypeHistory::of(Value::Number(y)) } else { 0 }
}
