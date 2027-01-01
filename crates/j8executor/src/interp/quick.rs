//! The common case of an operation (numbers, plain values, a branch) without a call, a frame access or a check of what
//! preparing the code has settled. Anything else is for the operation's [`handler`], which has the one full
//! implementation. Only code whose operands [`fits`] accepted runs so. With tail calls each is a handler that jumps to
//! the next; without, [`run`] goes from one to the next in a loop. Nothing keeps the frame's `pc` for them.

use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, Insn, Op};
#[cfg(tail_calls)]
use j8framework::Error;
use j8framework::{BinaryOp, CompareOp, Env, Numbers, Scope, Value, ValueKind};

use super::Step;
#[cfg(tail_calls)]
use super::{Handler, handler};
#[cfg(tail_calls)]
use crate::Flow;
use crate::{Budget, ExecutionData, Executor, Loaded, State, ic};
#[cfg(not(tail_calls))]
use crate::{Frame, LoadedRef};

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

/// Calls the macro `$then` with every operation that has a common case.
macro_rules! with_common {
    ($then:ident) => {
        $then! {
            Mov, LoadInt, LoadConst, LoadUndefined, LoadNull, LoadTrue, LoadFalse, LoadHole, Add, Sub, Mul, Div, Mod, And,
            Or, Xor, Shl, Sar, Shr, AddImm, AndImm, OrImm, XorImm, ShlImm, SarImm, ShrImm, Neg, Seq, Sne, Slt, Sle, Sgt, Sge,
            Jump, JumpLong, JumpLoop, LoopInc, JumpIfEq, JumpIfNe, JumpIfLt, JumpIfLe, JumpIfGt, JumpIfGe, JumpIfNotLt,
            JumpIfNotLe, JumpIfNotGt, JumpIfNotGe, JumpIfEqImm, JumpIfNeImm, JumpIfLtImm, JumpIfLeImm, JumpIfGtImm,
            JumpIfGeImm, JumpIfNotLtImm, JumpIfNotLeImm, JumpIfNotGtImm, JumpIfNotGeImm, JumpIfTrue, JumpIfFalse,
            JumpIfUndefined, JumpIfNotUndefined, JumpIfNull, JumpIfNotNull, JumpIfNullish, JumpIfNotNullish, LogicalNot,
            ToNumber, ToNumeric, CheckHole, ContextOf, ContextUp, LoadContext, StoreContext,
            LoadGlobal, GetNamed, SetNamed, SetNamedSloppy, GetKeyed, SetKeyed, SetKeyedSloppy,
        }
    };
}

/// The code of every operation with a common case, to match an instruction's against.
#[cfg(not(tail_calls))]
#[expect(non_upper_case_globals, reason = "named as the operations are")]
mod code {
    use super::Op;

    macro_rules! codes {
        ($($op:ident,)*) => { $(pub(super) const $op: u16 = Op::$op.code();)* };
    }
    with_common!(codes);
}

/// The quick handler of `op`, if it has one; `record`: a tier reads the type histories.
#[cfg(tail_calls)]
pub(super) fn of(op: Op, record: bool) -> Option<Handler> {
    if record { pick::<true>(op) } else { pick::<false>(op) }
}

#[cfg(tail_calls)]
fn pick<const RECORD: bool>(op: Op) -> Option<Handler> {
    macro_rules! handlers {
        ($($op:ident,)*) => {
            match op {
                $(Op::$op => quick::<{ Op::$op.code() }, RECORD>,)*
                _ => return None,
            }
        };
    }
    let h: Handler = with_common!(handlers);
    Some(h)
}

/// Whether [`run`] can run code with `w` in it: it does not run `w`, or `w` names only registers below `registers` and
/// places in the code (see [`fits`]).
#[cfg(not(tail_calls))]
pub(super) fn runs(w: Insn, at: usize, len: usize, registers: usize) -> bool {
    let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
    match w.code() {
        // The callee, the receiver and the arguments
        CALL => d < registers && b + 2 + a <= registers,
        CALL_GLOBAL => b + 2 + a <= registers,
        RETURN => a < registers,
        _ => !has(w) || fits(w, at, len, registers),
    }
}

/// Whether `w` has a common case.
#[cfg(not(tail_calls))]
fn has(w: Insn) -> bool {
    macro_rules! known {
        ($($op:ident,)*) => { matches!(w.code(), $(code::$op)|*) };
    }
    with_common!(known)
}

/// Where the running frame is: its code, its next step and its registers.
#[cfg(not(tail_calls))]
#[derive(Clone, Copy)]
pub(super) struct At<'e, 'scope> {
    pub(super) loaded: &'e Loaded,
    pub(super) prepared: &'e ExecutionData,
    pub(super) pc: *const Step,
    pub(super) regs: *mut Value<'scope>,
}

/// Runs instructions in their common case from `at` on, through plain calls and returns, and is back at the first that
/// is not: nothing of it is done, and the running frame's `pc` is at it. One loop for all of them is what stable Rust
/// has in place of the jumps from handler to handler.
///
/// `None`: another frame runs than the one it began in.
///
/// # Safety
/// `at` is the running frame's, and [`runs`] holds for every instruction of its code.
#[cfg(not(tail_calls))]
#[inline(never)]
pub(super) unsafe fn run<'scope, const RECORD: bool>(exe: &Executor<'_>, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, at: At<'_, 'scope>, budget: &mut Budget<'_>) -> Option<*const Step> {
    let mut now = at;
    let level = st.frames.len();
    loop {
        macro_rules! step {
            ($($op:ident,)*) => {
                // SAFETY: the next step or the branch's target is a step too, at worst the last, which no arm takes
                match unsafe { (*now.pc).insn.code() } {
                    $(code::$op => unsafe { common::<{ Op::$op.code() }, RECORD>(exe, a, now.loaded, now.prepared, now.pc, budget, now.regs) },)*
                    CALL => {
                        if !RECORD && let Some(to) = unsafe { called::<false>(exe, a, st, now, budget) } {
                            now = to;
                            budget.tick -= 1;
                            continue;
                        }
                        None
                    }
                    CALL_GLOBAL => {
                        if !RECORD && let Some(to) = unsafe { called_by_name(exe, a, st, now, budget) } {
                            now = to;
                            budget.tick -= 1;
                            continue;
                        }
                        None
                    }
                    RETURN => {
                        if !RECORD && let Some(to) = unsafe { returned(exe, a, st, now, budget) } {
                            now = to;
                            budget.tick -= 1;
                            continue;
                        }
                        None
                    }
                    _ => None,
                }
            };
        }
        let Some(by) = with_common!(step) else { break };
        // SAFETY: as above
        now.pc = unsafe { now.pc.offset(by) };
        budget.tick -= 1;
    }
    // Calls and returns in equal number may have led to another frame of the same height, of the same code or not
    if st.frames.len() == level && core::ptr::eq(now.loaded, at.loaded) && now.regs == at.regs {
        return Some(now.pc);
    }
    st.f_mut().pc = unsafe { now.pc.offset_from_unsigned(now.prepared.steps.as_ptr()) };
    None
}

#[cfg(not(tail_calls))]
const CALL: u16 = Op::Call.code();
#[cfg(not(tail_calls))]
const CALL_GLOBAL: u16 = Op::CallGlobal.code();
#[cfg(not(tail_calls))]
const RETURN: u16 = Op::Return.code();

/// A call of a plain function of the same realm, with its arguments in place: the start of its code, in a frame of its
/// own. `None`, with nothing done, for any other callee, when a check is due and when the receiver is to be wrapped.
///
/// # Safety
/// As in [`run`], and `at.pc` is a `Call`, or a `CallGlobal` when it is `NAMED`.
#[cfg(not(tail_calls))]
#[inline]
unsafe fn called<'e, 'scope, const NAMED: bool>(exe: &Executor<'_>, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, at: At<'e, 'scope>, budget: &Budget<'_>) -> Option<At<'e, 'scope>> {
    let (w, pc) = unsafe { ((*at.pc).insn, at.pc.offset_from_unsigned(at.prepared.steps.as_ptr())) };
    let (argc, window) = (usize::from(w.a()), usize::from(w.b()));
    // What a getter gives, and a global that is not known yet, is not in the cache
    let (callee, this) = if NAMED { (at.prepared.global_ic(pc).get(a.context.script_scope, a.context.global)?, Value::Undefined) } else { unsafe { (*at.regs.add(window), *at.regs.add(window + 1)) } };
    let closure = callee.as_object()?.closure()?;
    // SAFETY: the code of a function that is reachable is alive, and nothing here collects
    let loaded: &'e Loaded = unsafe { closure.code?.get() };
    let (code, prepared) = (&loaded.body.get()?.code, loaded.prepared.get()?);
    let wraps = loaded.wraps_this && this.as_object().is_none();
    if loaded.class_constructor
        || wraps && !this.is_nullish()
        || prepared.keeps_args
        || !prepared.fits
        || prepared.mode.get() != at.prepared.mode.get()
        || a.is_foreign(loaded.realm)
        || a.profiler.is_enabled()
        || st.level() + 1 >= crate::STACK_LIMIT
        || exe.owed.get() != 0
        || !budget.runs_on()
    {
        return None;
    }
    let f = st.f_mut();
    (f.insn, f.pc) = (pc, pc + 1);
    let (base, ret) = (f.base + window, f.base + if NAMED { window } else { usize::from(w.d()) });
    let (top, had) = (base + prepared.registers, st.regs.len());
    if had < top {
        crate::grow(&mut st.regs, top);
    } else {
        st.regs.truncate(top);
    }
    let passed = argc.min(usize::from(code.params));
    if let Some(stale) = st.regs.get_mut(base + 2 + passed..had.min(top)) {
        crate::clear(stale);
    }
    if NAMED {
        st.regs[base] = callee;
    }
    if NAMED || wraps {
        // The function's realm is the running one
        st.regs[base + 1] = if wraps { Value::Object(a.context.global) } else { this };
    }
    let side = st.side.len();
    st.side.extend_from_slice(&[Value::Undefined, Value::Uninit]);
    st.frames.push(Frame { func: closure.func, loaded: LoadedRef::from(loaded), pc: 0, insn: 0, base, top, ret, side, argc, construct: false });
    Some(At { loaded, prepared, pc: prepared.steps.as_ptr(), regs: st.window() })
}

/// [`called`] for a `CallGlobal`: apart, as a second copy of it in [`run`] makes every other instruction there slower.
///
/// # Safety
/// As in [`called`].
#[cfg(not(tail_calls))]
#[inline(never)]
unsafe fn called_by_name<'e, 'scope>(exe: &Executor<'_>, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, at: At<'e, 'scope>, budget: &Budget<'_>) -> Option<At<'e, 'scope>> {
    unsafe { called::<true>(exe, a, st, at, budget) }
}

/// The return to a caller that waits in the same execution, for which nothing else is to be done: where it goes on.
/// `None`, with nothing done, when there is.
///
/// # Safety
/// As in [`run`], and `at.pc` is a `Return`.
#[cfg(not(tail_calls))]
#[inline]
unsafe fn returned<'e, 'scope>(exe: &Executor<'_>, a: &Scope<'scope, '_>, st: &mut State<'scope>, at: At<'e, 'scope>, budget: &Budget<'_>) -> Option<At<'e, 'scope>> {
    let [.., caller, f] = st.frames.as_slice() else { return None };
    // SAFETY: a waiting frame's code is alive, and nothing here collects
    let loaded: &'e Loaded = unsafe { caller.loaded.get() };
    let prepared = loaded.prepared.get()?;
    let next = caller.pc;
    if next >= prepared.steps.len() || f.construct || !prepared.fits || prepared.mode.get() != at.prepared.mode.get() || a.is_foreign(loaded.realm) || exe.owed.get() != 0 || !budget.runs_on() {
        return None;
    }
    let v = unsafe { *at.regs.add(usize::from((*at.pc).insn.a())) };
    let done = st.pop_frame()?;
    st.put(done.ret, v);
    Some(At { loaded, prepared, pc: prepared.step(next), regs: st.window() })
}

/// Runs the instruction at `pc` in its common case and jumps to the next one, else to the operation's [`handler`].
#[cfg(tail_calls)]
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
        if let Some(by) = common::<OP, RECORD>(exe, a, loaded, prepared, pc, budget, regs) {
            let pc = pc.offset(by);
            budget.tick -= 1;
            let h = (*pc).handler.get();
            tail!(h(exe, a, st, loaded, prepared, pc, budget, regs))
        }
    }
    tail!(handler::<OP, RECORD>(exe, a, st, loaded, prepared, pc, budget, regs))
}

/// Runs the instruction in its common case: how many steps to go on by, or `None` with nothing changed.
///
/// # Safety
/// As in [`quick`].
#[expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each")]
#[inline(always)]
unsafe fn common<'scope, const OP: u16, const RECORD: bool>(
    exe: &Executor<'_>,
    a: &Scope<'scope, '_>,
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
        if !t.settled() {
            Some(t)
        } else if cfg!(tail_calls) {
            // The operation's own handler sees to it
            return None;
        } else {
            None
        }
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
            set(w.d(), get(w.a()).as_object()?.closure()?.env.map_or(Value::Undefined, Value::context));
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
        Op::StoreContext => {
            let e = get(w.a()).as_context()?;
            Env::set(e, a.mc, Executor::env_index(w.b()), get(w.d()));
            1
        }
        Op::LoadGlobal => {
            set(w.d(), prepared.global_ic(at()).get(a.context.script_scope, a.context.global)?);
            1
        }
        Op::GetNamed => {
            set(w.d(), prepared.property_ic(at()).get(get(w.a()).as_object()?)?);
            1
        }
        Op::SetNamed | Op::SetNamedSloppy => {
            if !prepared.property_ic(at()).set(a.mc, get(w.a()).as_object()?, get(w.d()), true) {
                return None;
            }
            1
        }
        // What a tier reads of them their own handler records
        Op::GetKeyed if !RECORD => {
            set(w.d(), a.element(get(w.a()).as_object()?, number(w.b())?)?);
            1
        }
        Op::SetKeyed | Op::SetKeyedSloppy if !RECORD => {
            if !a.put_element(get(w.a()).as_object()?, number(w.b())?, get(w.d())) {
                return None;
            }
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
