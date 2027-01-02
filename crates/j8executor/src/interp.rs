//! The interpreter of the instruction set of Discussion #153: one arm per operation.
//!
//! Registers are read and written through the running frame's `base`. A call's window is the caller's topmost live
//! registers; the callee's frame starts at the window, and its result goes to the register the instruction names.

use alloc::{boxed::Box, vec::Vec};
use core::cell::Cell;

use functable::JumpTable;
use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, Insn, Intrinsic, LiteralValue, NativeContextIndex, Op, Runtime};
use j8framework::{BinaryOp, CompareOp, ContextKind, ContextShape, Env, Error, ErrorKind, FuncId, JsSymbol, Numbers, ObjectData, Property, Scope, ShapeId, UnaryOp, Value, ValueKind};

use crate::{Args, Budget, ExecutionData, Executor, Flow, Found, Halt, Loaded, MUST_CALL_SUPER, NO_RESULT, State, ic};

/// `become`: a macro, as the feature gate is checked when the code is parsed, before `cfg` removes it.
#[cfg(tail_calls)]
macro_rules! tail {
    ($call:expr) => {
        become $call
    };
}

mod quick;

/// The kinds `istype` tests, by its immediate.
const TYPE_NAMES: [&str; 8] = ["number", "string", "symbol", "boolean", "bigint", "undefined", "function", "object"];

impl Executor<'_> {
    /// Runs one instruction of the running frame, operation `OP`; `f.insn` is its index and `f.pc` the next one.
    /// Monomorphised per operation (see [`HANDLERS`]): each `match` below folds to one arm or to None, and the operation's
    /// spec is a constant. The arms are in several functions because code recurses through many of them (a getter, a
    /// `valueOf`, a callback), and a build that does not optimize gives a function room for every arm it has.
    /// `RECORD`: the instruction records its type history.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_op<'scope, const OP: u16, const RECORD: bool>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Flow<'scope>, Error> {
        let history = RECORD && const { matches!(Self::op_of(OP).spec().feedback(), FeedbackKind::TypeHistory) };
        let before = if history { Some(Self::record_operands::<OP>(st, prepared, w)) } else { None };
        let at = st.f().insn;
        if RECORD && const { matches!(Self::op_of(OP).spec().feedback(), FeedbackKind::Element) } {
            let f = st.f();
            prepared.type_history(at).record_element(st.regs[f.base + usize::from(w.a())], st.regs[f.base + usize::from(w.b())]);
        }
        if RECORD && const { matches!(Self::op_of(OP).spec().feedback(), FeedbackKind::TypeHistory | FeedbackKind::Element) } && prepared.type_history(at).settled() {
            Step::settle(prepared, at);
        }
        let flow = if let Some(flow) = self.step_value::<OP>(a, st, loaded, w)? {
            flow
        } else if let Some(flow) = self.step_branch::<OP>(a, st, loaded, prepared, w, budget)? {
            flow
        } else if let Some(flow) = self.step_object::<OP>(a, st, loaded, prepared, w, budget)? {
            flow
        } else if let Some(flow) = self.step_scope::<OP>(a, st, loaded, prepared, w, budget)? {
            flow
        } else if let Some(flow) = self.step_construct::<OP>(a, st, prepared, w, budget)? {
            flow
        } else if let Some(flow) = self.step_other::<OP>(a, st, loaded, w)? {
            flow
        } else {
            return Err(a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", const { Self::op_of(OP) }.spec().mnemonic())));
        };
        if let Some(operands) = before
            && const { !matches!(Self::op_of(OP).spec().fmt(), Fmt::B) }
        {
            let f = st.f();
            // SAFETY: a running frame's code is alive, and stays where it is until the next collection; the instruction can have collected
            unsafe { f.loaded.get() }.prepared().type_history(f.insn).record_result(operands, st.regs[f.base + usize::from(w.d())]);
        }
        Ok(flow)
    }

    /// The type history (Discussion #153, 6a) before the instruction: the types of its operands.
    #[inline]
    fn record_operands<const OP: u16>(st: &State<'_>, prepared: &ExecutionData, w: Insn) -> u8 {
        let f = st.f();
        // `B` names `a, b, off`; the others `d, a, b`
        let [p, q, r] = const { Self::op_of(OP).spec().args() };
        let (first, second) = if const { matches!(Self::op_of(OP).spec().fmt(), Fmt::B) } { (p, q) } else { (q, r) };
        let reg = |arg: Arg, i: u16| if arg == Arg::Reg { ic::TypeHistory::of(st.regs[f.base + usize::from(i)]) } else { 0 };
        let operands = reg(first, w.a()) | reg(second, w.b());
        prepared.type_history(f.insn).record(operands);
        operands
    }

    /// Constants, arithmetic, comparisons, conversions.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_value<'scope, const OP: u16>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, w: Insn) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, x, y) = (f.base + usize::from(w.d()), f.base + usize::from(w.a()), f.base + usize::from(w.b()));
        match op {
            // ---- moves and constants ----
            Op::Mov => st.regs[d] = st.regs[x],
            Op::LoadInt => st.regs[d] = Value::Number(f64::from(w.imm32().cast_signed())),
            Op::LoadConst => st.regs[d] = Self::pool_value(a, loaded, w.imm32() as usize),
            Op::LoadUndefined => st.regs[d] = Value::Undefined,
            Op::LoadNull => st.regs[d] = Value::Null,
            Op::LoadTrue => st.regs[d] = Value::Bool(true),
            Op::LoadFalse => st.regs[d] = Value::Bool(false),
            Op::LoadHole => st.regs[d] = Value::Uninit,
            // ---- arithmetic ----
            Op::Add => st.regs[d] = Self::binary(a, BinaryOp::Add, st.regs[x], st.regs[y])?,
            Op::Sub => st.regs[d] = Self::binary(a, BinaryOp::Sub, st.regs[x], st.regs[y])?,
            Op::Mul => st.regs[d] = Self::binary(a, BinaryOp::Mul, st.regs[x], st.regs[y])?,
            Op::Div => st.regs[d] = Self::binary(a, BinaryOp::Div, st.regs[x], st.regs[y])?,
            Op::Mod => st.regs[d] = Self::binary(a, BinaryOp::Rem, st.regs[x], st.regs[y])?,
            Op::Exp => st.regs[d] = Self::binary(a, BinaryOp::Exp, st.regs[x], st.regs[y])?,
            Op::And => st.regs[d] = Self::binary(a, BinaryOp::BitAnd, st.regs[x], st.regs[y])?,
            Op::Or => st.regs[d] = Self::binary(a, BinaryOp::BitOr, st.regs[x], st.regs[y])?,
            Op::Xor => st.regs[d] = Self::binary(a, BinaryOp::BitXor, st.regs[x], st.regs[y])?,
            Op::Shl => st.regs[d] = Self::binary(a, BinaryOp::Shl, st.regs[x], st.regs[y])?,
            Op::Sar => st.regs[d] = Self::binary(a, BinaryOp::Shr, st.regs[x], st.regs[y])?,
            Op::Shr => st.regs[d] = Self::binary(a, BinaryOp::UShr, st.regs[x], st.regs[y])?,
            Op::AddImm => {
                let v = st.regs[x];
                let imm = w.imm16();
                st.regs[d] = match v.as_number() {
                    Some(n) => Value::Number(n + f64::from(imm)),
                    None => a.increment_safe(v, i8::try_from(imm).map_err(|_| a.throw(ErrorKind::Range, "an increment out of range"))?)?,
                };
            }
            Op::AndImm => st.regs[d] = Self::binary(a, BinaryOp::BitAnd, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::OrImm => st.regs[d] = Self::binary(a, BinaryOp::BitOr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::XorImm => st.regs[d] = Self::binary(a, BinaryOp::BitXor, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::ShlImm => st.regs[d] = Self::binary(a, BinaryOp::Shl, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::SarImm => st.regs[d] = Self::binary(a, BinaryOp::Shr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::ShrImm => st.regs[d] = Self::binary(a, BinaryOp::UShr, st.regs[x], Value::Number(f64::from(w.imm16())))?,
            Op::Neg => {
                let v = st.regs[x];
                st.regs[d] = match v.as_number() {
                    Some(n) => Value::Number(-n),
                    None => a.unary_safe(UnaryOp::Neg, v)?,
                };
            }
            Op::Not => st.regs[d] = a.unary_safe(UnaryOp::BitNot, st.regs[x])?,
            // ---- comparisons ----
            Op::Seq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::Sne => st.regs[d] = Value::Bool(!Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::LooseEq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Eq, st.regs[x], st.regs[y])?),
            Op::Slt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::Sle => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::Sgt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::Sge => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            // ---- operators with JS semantics only ----
            Op::TypeOf => st.regs[d] = a.unary_safe(UnaryOp::Typeof, st.regs[x])?,
            Op::TestTypeOf => {
                let t = a.type_of(st.regs[x]);
                st.regs[d] = Value::Bool(TYPE_NAMES.get(usize::from(w.b())).is_some_and(|want| *want == t));
            }
            Op::TestNull => st.regs[d] = Value::Bool(matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::TestUndefined => st.regs[d] = Value::Bool(matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::TestUndetectable => st.regs[d] = Value::Bool(st.regs[x].is_nullish()),
            Op::ToBoolean => st.regs[d] = Value::Bool(a.to_boolean(st.regs[x])),
            Op::LogicalNot => st.regs[d] = Value::Bool(!a.to_boolean(st.regs[x])),
            Op::ToNumber => {
                let v = st.regs[x];
                st.regs[d] = if v.is_number() { v } else { a.to_number_safe(v)?.into() };
            }
            Op::ToNumeric => {
                let v = st.regs[x];
                st.regs[d] = if v.is_number() { v } else { a.to_numeric_safe(v)?.into() };
            }
            Op::ToString => st.regs[d] = a.to_string_safe(st.regs[x])?.into(),
            Op::ToName => {
                let v = st.regs[x];
                st.regs[d] = a.to_property_key_safe(v)?.into();
            }
            Op::ToObject => st.regs[d] = a.to_object(st.regs[x])?.into(),
            _ => return Ok(None),
        }
        Ok(Some(Flow::Next))
    }

    /// Jumps, and the return.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_branch<'scope, const OP: u16>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (x, y) = (f.base + usize::from(w.a()), f.base + usize::from(w.b()));
        let k = usize::from(w.b());
        let jump = |st: &mut State<'scope>, off: i64| {
            let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + off;
            st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
        };
        let branch = |st: &mut State<'scope>, take: bool| {
            if take {
                jump(st, i64::from(w.off()));
            }
        };
        match op {
            // ---- control flow ----
            Op::Jump => jump(st, i64::from(w.off())),
            Op::JumpLong => jump(st, i64::from(w.imm32().cast_signed())),
            Op::JumpLoop => {
                let n = Self::count_loop(prepared, f.insn);
                jump(st, i64::from(w.off()));
                if self.tiering.get() && self.tier_osr(a, st, budget, n, f.insn)? {
                    return Ok(Some(Flow::Frame));
                }
                return Ok(Some(self.back_edge(a, budget)));
            }
            Op::LoopInc => {
                let v = Self::binary(a, BinaryOp::Add, st.regs[x], Value::Number(1.0))?;
                st.regs[x] = v;
                if Self::compare(a, CompareOp::Lt, v, st.regs[y])? {
                    // SAFETY: a running frame's code is alive, and stays where it is until the next collection
                    let n = Self::count_loop(unsafe { st.f().loaded.get() }.prepared(), f.insn);
                    jump(st, i64::from(w.off()));
                    if self.tiering.get() && self.tier_osr(a, st, budget, n, f.insn)? {
                        return Ok(Some(Flow::Frame));
                    }
                    return Ok(Some(self.back_edge(a, budget)));
                }
            }
            Op::JumpIfEq => branch(st, Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::JumpIfNe => branch(st, !Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::JumpIfLt => branch(st, Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::JumpIfLe => branch(st, Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::JumpIfGt => branch(st, Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::JumpIfGe => branch(st, Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            Op::JumpIfEqImm => branch(st, Self::compare(a, CompareOp::StrictEq, st.regs[x], Self::imm(w))?),
            Op::JumpIfNeImm => branch(st, !Self::compare(a, CompareOp::StrictEq, st.regs[x], Self::imm(w))?),
            Op::JumpIfLtImm => branch(st, Self::compare(a, CompareOp::Lt, st.regs[x], Self::imm(w))?),
            Op::JumpIfLeImm => branch(st, Self::compare(a, CompareOp::Le, st.regs[x], Self::imm(w))?),
            Op::JumpIfGtImm => branch(st, Self::compare(a, CompareOp::Gt, st.regs[x], Self::imm(w))?),
            Op::JumpIfGeImm => branch(st, Self::compare(a, CompareOp::Ge, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotLt => branch(st, !Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::JumpIfNotLe => branch(st, !Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::JumpIfNotGt => branch(st, !Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::JumpIfNotGe => branch(st, !Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            Op::JumpIfNotLtImm => branch(st, !Self::compare(a, CompareOp::Lt, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotLeImm => branch(st, !Self::compare(a, CompareOp::Le, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotGtImm => branch(st, !Self::compare(a, CompareOp::Gt, st.regs[x], Self::imm(w))?),
            Op::JumpIfNotGeImm => branch(st, !Self::compare(a, CompareOp::Ge, st.regs[x], Self::imm(w))?),
            Op::JumpTable => {
                if let Some(n) = st.regs[x].as_number()
                    && n.fract() == 0.0
                {
                    #[expect(clippy::cast_possible_truncation, reason = "a case index")]
                    let case = n as i64 - i64::from(w.d().cast_signed());
                    let Some(Constant::JumpTable(cases)) = loaded.body().code.constants.get(k) else { unreachable!("a jump table") };
                    if let Some(&o) = usize::try_from(case).ok().and_then(|i| cases.get(i))
                        && o != u32::MAX
                    {
                        jump(st, i64::from(o));
                    }
                }
            }
            Op::Return => {
                // The check belongs to [[Construct]], after the body: no handler of this frame catches it.
                let v = match self.constructed(a, st, loaded, st.regs[x]) {
                    Ok(v) => v,
                    Err(e) => {
                        st.pop_frame();
                        return Err(e);
                    }
                };
                return Ok(Some(st.returned(v)));
            }
            Op::Debugger => {
                if self.debug.is_some() {
                    self.debug_break(a, st, st.level(), true);
                }
            }
            Op::Unreachable | Op::Abort => return Err(a.throw(ErrorKind::Type, "unreachable code was reached")),
            // ---- branches on JS values ----
            Op::JumpIfTrue => branch(st, a.to_boolean(st.regs[x])),
            Op::JumpIfFalse => branch(st, !a.to_boolean(st.regs[x])),
            Op::JumpIfUndefined => branch(st, matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::JumpIfNotUndefined => branch(st, !matches!(st.regs[x].kind(), ValueKind::Undefined)),
            Op::JumpIfNull => branch(st, matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNotNull => branch(st, !matches!(st.regs[x].kind(), ValueKind::Null)),
            Op::JumpIfNullish => branch(st, st.regs[x].is_nullish()),
            Op::JumpIfNotNullish => branch(st, !st.regs[x].is_nullish()),
            Op::JumpIfReceiver => branch(st, st.regs[x].as_object().is_some()),
            _ => return Ok(None),
        }
        Ok(Some(Flow::Next))
    }

    /// Literals, closures and properties.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_object<'scope, const OP: u16>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, x, y) = (f.base + usize::from(w.d()), f.base + usize::from(w.a()), f.base + usize::from(w.b()));
        let k = usize::from(w.b());
        match op {
            // ---- literals and closures ----
            Op::NewClosure => {
                let env = st.regs[x].as_context();
                st.regs[d] = self.create_closure(a, loaded, k, env).into();
            }
            Op::NewObject => st.regs[d] = Self::object_literal(a, loaded, w.imm32() as usize).into(),
            Op::NewObjectEmpty => st.regs[d] = a.object().into(),
            Op::NewArray => st.regs[d] = Self::array_literal(a, loaded, w.imm32() as usize)?,
            Op::NewArrayEmpty => st.regs[d] = a.array(Vec::new()).into(),
            Op::NewRegExp => st.regs[d] = Self::regexp_literal(a, loaded, k, w.a())?,
            Op::GetTemplateObject => st.regs[d] = Self::template_object(a, loaded, f.func, w.imm32() as usize)?.into(),
            Op::NewMappedArguments => {
                let env = st.regs[x].as_context();
                st.regs[d] = self.arguments(a, st, env, false)?;
            }
            Op::NewUnmappedArguments => st.regs[d] = self.arguments(a, st, None, true)?,
            Op::NewRestParameter => {
                let formals = usize::from(loaded.body().code.params);
                let rest = f.args(&st.side).get(formals..).unwrap_or(&[]).to_vec();
                st.regs[d] = a.array(rest).into();
            }
            // ---- properties ----
            Op::GetNamed => {
                let (obj, ic) = (st.regs[x], prepared.property_ic(f.insn));
                if let Some(getter) = obj.as_object().and_then(|o| ic.getter(o)) {
                    return Self::served(budget, self.call_from(a, st, getter.into(), obj, Args::Values(&[]), f.top, d)).map(Some);
                }
                st.regs[d] = Self::get_named(a, ic, obj, Self::name_at(loaded, k))?;
            }
            Op::SetNamed | Op::SetNamedSloppy => {
                let (obj, v, ic) = (st.regs[x], st.regs[d], prepared.property_ic(f.insn));
                if let Some(setter) = obj.as_object().and_then(|o| ic.setter(o)) {
                    return Self::served(budget, self.call_from(a, st, setter.into(), obj, Args::Values(&[v]), f.top, NO_RESULT)).map(Some);
                }
                Self::set_named(a, ic, obj, Self::name_at(loaded, k), v, op == Op::SetNamed)?;
            }
            Op::DefineNamed => {
                let v = st.regs[d];
                let name = Self::name_at(loaded, k);
                if let Some(ob) = st.regs[x].as_object() {
                    Self::define_named(a, prepared.property_ic(f.insn), ob, name, v)?;
                }
            }
            Op::GetPrivate => st.regs[d] = Self::get_private(a, prepared.property_ic(f.insn), st.regs[x], st.regs[y])?,
            Op::SetPrivate => Self::set_private(a, prepared.property_ic(f.insn), st.regs[x], st.regs[y], st.regs[d])?,
            Op::DefinePrivate => Self::define_private(a, prepared.property_ic(f.insn), st.regs[x], st.regs[y], st.regs[d])?,
            Op::HasPrivate => st.regs[d] = Value::Bool(Self::has_private(a, prepared.property_ic(f.insn), st.regs[x], st.regs[y])?),
            Op::GetNamedSuper => {
                let name = a.name_string(Self::name_at(loaded, k)).into();
                st.regs[d] = a.super_get(st.regs[x], name, st.regs[d])?;
            }
            Op::GetKeyed => st.regs[d] = a.get_keyed_safe(st.regs[x], st.regs[y])?,
            Op::SetKeyed | Op::SetKeyedSloppy => a.put_keyed_safe(st.regs[x], st.regs[y], st.regs[d], op == Op::SetKeyed)?,
            Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral | Op::DefineInLiteralNamed | Op::DefineKeyedNamed => {
                Self::define_literal(a, st.regs[x], st.regs[y], st.regs[d], matches!(op, Op::DefineInLiteralNamed | Op::DefineKeyedNamed))?;
            }
            Op::DeleteStrict | Op::DeleteSloppy => {
                let ok = a.delete_keyed_safe(st.regs[x], st.regs[y])?;
                if op == Op::DeleteStrict && !ok {
                    return Err(a.delete_failure(st.regs[x], st.regs[y]));
                }
                st.regs[d] = Value::Bool(ok);
            }
            Op::In => st.regs[d] = Value::Bool(a.has_keyed_safe(st.regs[y], st.regs[x])?),
            Op::InstanceOf => st.regs[d] = Value::Bool(a.instance_of_safe(st.regs[x], st.regs[y])?),
            _ => return Ok(None),
        }
        Ok(Some(Flow::Next))
    }

    /// Globals, lookup slots, modules, contexts and the checks of what they hold.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_scope<'scope, const OP: u16>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, x) = (f.base + usize::from(w.d()), f.base + usize::from(w.a()));
        let k = usize::from(w.b());
        match op {
            // ---- globals, lookup slots, modules ----
            Op::LoadGlobal | Op::LoadGlobalTypeof => {
                let (name, ic, global) = (Self::name_at(loaded, w.imm32() as usize), prepared.global_ic(f.insn), a.context.global);
                if let Some(getter) = ic.getter(a.context.script_scope, global) {
                    return Self::served(budget, self.call_from(a, st, getter.into(), global.into(), Args::Values(&[]), f.top, d)).map(Some);
                }
                st.regs[d] = self.global_load(a, ic, name, op == Op::LoadGlobalTypeof)?;
            }
            Op::StoreGlobal | Op::StoreGlobalSloppy => {
                let name = Self::name_at(loaded, w.imm32() as usize);
                self.global_store(a, prepared.global_ic(f.insn), name, st.regs[d], op == Op::StoreGlobal)?;
            }
            Op::LoadLookup | Op::LoadLookupTypeof => {
                let name = Self::name_at(loaded, k);
                st.regs[d] = self.lookup_load(a, st.regs[x].as_context(), name, op == Op::LoadLookupTypeof)?;
            }
            Op::StoreLookupStrict | Op::StoreLookupSloppy => {
                let name = Self::name_at(loaded, k);
                self.lookup_store(a, st.regs[x].as_context(), name, st.regs[d], op == Op::StoreLookupStrict)?;
            }
            Op::StoreLookupHoisting => {
                let name = Self::name_at(loaded, k);
                let env = self.declaration_context(st.regs[x].as_context());
                self.lookup_store(a, env, name, st.regs[d], false)?;
            }
            Op::InitializeLookupThis => {
                let Found::Slot(c, i, _) = self.lexical_slot(st.regs[x].as_context(), "this") else {
                    return Err(a.throw(ErrorKind::Reference, "Missing derived constructor this binding"));
                };
                if !matches!(c.load(i).kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, "Super constructor may only be called once"));
                }
                Env::set(c, a.mc, i, st.regs[d]);
            }
            Op::DeleteLookup => {
                let name = Self::name_at(loaded, k);
                st.regs[d] = Value::Bool(match self.lookup(a, st.regs[x].as_context(), name)? {
                    Found::Slot(..) | Found::Import(_) => false,
                    Found::Object(o) | Found::With(o) => a.delete(Value::Object(o), name)?,
                    Found::Nothing => true,
                });
            }
            Op::LoadModule => {
                let cell = w.imm32().cast_signed();
                if cell >= 0 {
                    return Err(a.throw(ErrorKind::Reference, "module export cells are context slots"));
                }
                st.regs[d] = self.import_value(a, loaded.base, u16::try_from(-1 - cell).unwrap_or(u16::MAX))?;
            }
            Op::StoreModule => return Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            // ---- contexts ----
            Op::LoadContext => {
                let e = Self::context(a, st.regs[x])?;
                st.regs[d] = e.load(Self::env_index(w.b()));
            }
            Op::StoreContext => {
                let e = Self::context(a, st.regs[x])?;
                Env::set(e, a.mc, Self::env_index(w.b()), st.regs[d]);
            }
            Op::ContextUp => {
                let mut e = Self::context(a, st.regs[x])?;
                for _ in 0..w.b() {
                    e = e.parent.ok_or_else(|| a.throw(ErrorKind::Reference, "no outer context"))?;
                }
                st.regs[d] = Value::context(e);
            }
            Op::NewFunctionContext => {
                let (shape, n) = loaded.scope_shape(k).map_or((None, 0), |(s, n)| (Some(s), n as usize));
                let extension = loaded.body().extension.then(|| ObjectData::default().alloc(a.mc));
                st.regs[d] = Value::context(Env::context(n, Value::Undefined, st.regs[x].as_context(), shape, extension).alloc(a.mc));
            }
            Op::NewBlockContext => st.regs[d] = loaded.block_context(a, k, st.regs[x].as_context()),
            Op::NewCatchContext => {
                let (shape, n) = loaded.scope_shape(k).map_or((None, 1), |(s, n)| (Some(s), (n as usize).max(1)));
                let e = Env::context(n, Value::Undefined, st.regs[d].as_context(), shape, None).alloc(a.mc);
                Env::set(e, a.mc, 0, st.regs[x]);
                st.regs[d] = Value::context(e);
            }
            Op::NewWithContext => {
                let obj = st.regs[x].as_object();
                let shape = Some(self.with_shape());
                st.regs[d] = Value::context(Env::context(0, Value::Undefined, st.regs[d].as_context(), shape, obj).alloc(a.mc));
            }
            Op::ContextOf => st.regs[d] = st.regs[x].as_object().and_then(|o| o.closure()).and_then(|c| c.env).map_or(Value::Undefined, Value::context),
            Op::LoadNewTarget => st.regs[d] = f.new_target(&st.side),
            // ---- checks ----
            Op::CheckHole => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(Self::uninitialized(a, Self::name_at(loaded, w.imm32() as usize)));
                }
            }
            Op::CheckSuperCalled => {
                if matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, MUST_CALL_SUPER));
                }
            }
            Op::CheckSuperNotCalled => {
                if !matches!(st.regs[d].kind(), ValueKind::Uninit) {
                    return Err(a.throw(ErrorKind::Reference, "Super constructor may only be called once"));
                }
            }
            Op::CheckSuperConstructor => {
                let c = st.regs[d];
                if !a.is_constructor(c) {
                    return Err(self.not_super(a, c, loaded));
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(Flow::Next))
    }

    /// What the engine runs for the code, iteration, generators and exceptions.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_other<'scope, const OP: u16>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, w: Insn) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, x, y) = (f.base + usize::from(w.d()), f.base + usize::from(w.a()), f.base + usize::from(w.b()));
        let jump = |st: &mut State<'scope>, off: i64| {
            let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + off;
            st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
        };
        match op {
            // ---- calls that run inside the instruction (the others: `step_call`) ----
            Op::FindConstructor => {
                let parent = match st.regs[x].as_object() {
                    Some(fo) => a.get_prototype_of(fo)?.map_or(Value::Null, Value::Object),
                    None => Value::Null,
                };
                st.regs[d] = Value::Bool(false);
                st.regs[d + 1] = parent;
            }
            Op::CallRuntime => {
                let (argc, win) = (usize::from(w.a()), y);
                let rt = Runtime::from_u16(w.d()).ok_or_else(|| a.throw(ErrorKind::Type, "unknown runtime function"))?;
                let args = st.regs[win..win + argc].to_vec();
                if rt == Runtime::LoadLookupSlotForCall {
                    let name = alloc::string::String::from(&**a.to_string(args.first().copied().unwrap_or_default())?);
                    let env = args.get(1).and_then(|c| c.as_context());
                    let (callee, receiver) = self.lookup_for_call(a, env, &name)?;
                    st.regs[win] = callee;
                    st.regs[win + 1] = receiver;
                } else {
                    st.regs[win] = self.runtime(a, loaded, rt, &args)?;
                }
            }
            Op::CallIntrinsic => {
                let (argc, win) = (usize::from(w.a()), y);
                let i = u8::try_from(w.d()).ok().and_then(Intrinsic::from_u8).ok_or_else(|| a.throw(ErrorKind::Type, "unknown intrinsic"))?;
                let args = st.regs[win..win + argc].to_vec();
                st.regs[win] = if i == Intrinsic::GetImportMetaObject { self.import_meta(a, loaded.base)? } else { self.intrinsic(a, i, &args)? };
            }
            // ---- iteration and generators ----
            Op::GetIterator => st.regs[d] = a.iterator_object_safe(st.regs[x])?,
            Op::ForInEnumerate => {
                let keys = a.for_in_keys(st.regs[x])?;
                st.regs[d] = a.array(keys).into();
            }
            Op::ForInPrepare => {
                let keys = st.regs[x];
                let len = keys.as_object().map_or(0, |k| k.elements().len());
                st.regs[d] = keys;
                st.regs[d + 1] = keys;
                st.regs[d + 2] = Value::Number(len as f64);
            }
            Op::ForInNext => {
                let receiver = st.regs[x];
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
                let i = st.regs[y + 3].as_number().unwrap_or(0.0) as usize;
                let key = |st: &State<'scope>| st.regs[y + 1].as_object().and_then(|keys| keys.elements().get(i)).unwrap_or_default();
                let still = a.has_keyed_safe(receiver, key(st))?;
                st.regs[d] = if still { key(st) } else { Value::Undefined };
            }
            Op::JumpIfForInDone => {
                let (i, n) = (st.regs[x].as_number().unwrap_or(0.0), st.regs[y].as_number().unwrap_or(0.0));
                if i >= n {
                    jump(st, i64::from(w.off()));
                }
            }
            Op::SuspendGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                let live = usize::from(w.b());
                let continuation = u32::try_from(f.pc).unwrap_or(u32::MAX);
                Self::coroutine_mut(a, co, |c| {
                    c.frame.regs.clear();
                    c.frame.regs.extend_from_slice(&st.regs[f.base..f.base + live]);
                    c.frame.context = None;
                    c.frame.continuation = continuation;
                    c.state = j8framework::CoroutineState::Suspended;
                });
                let v = st.regs[d];
                return Ok(Some(st.returned(v)));
            }
            Op::ResumeGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                Self::coroutine(co, |c| {
                    st.regs[f.base..f.base + c.frame.regs.len()].copy_from_slice(&c.frame.regs);
                    st.regs[d] = c.input;
                });
            }
            Op::GeneratorSwitch => {
                if let Some(co) = st.regs[x].as_object().filter(|o| matches!(&o.borrow().kind, j8framework::ObjectKind::Coroutine(_))) {
                    let continuation = Self::coroutine(co, |c| c.frame.continuation);
                    st.f_mut().pc = continuation as usize;
                }
            }
            // ---- exceptions ----
            Op::Throw => return Err(a.throw_value(st.regs[x])),
            Op::ReThrow => return Err(a.rethrow(st.regs[x])),
            Op::SwapPendingMessage => {
                let pending = core::mem::replace(&mut st.message, st.regs[x]);
                st.regs[d] = pending;
            }
            _ => return Ok(None),
        }
        Ok(Some(Flow::Next))
    }

    /// Calls through the frames.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_call<'scope, const OP: u16, const RECORD: bool>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Flow<'scope>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, y) = (f.base + usize::from(w.d()), f.base + usize::from(w.b()));
        match op {
            Op::Call => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                if RECORD {
                    Self::record_call(prepared, f.insn, callee);
                }
                Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count: argc }, win, d))
            }
            Op::CallNamed => {
                let (argc, win) = (usize::from(w.a()), y);
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.called_named(a, prepared.property_ic(f.insn), st.regs[win + 1], name)?;
                st.regs[win] = callee;
                // A getter can have been collected in, which moves the receiver and this code
                let receiver = st.regs[win + 1];
                // SAFETY: a running frame's code is alive, and stays where it is until the next collection
                if RECORD {
                    Self::record_call(unsafe { st.f().loaded.get() }.prepared(), f.insn, callee);
                }
                Self::served(budget, self.call_from(a, st, callee, receiver, Args::Regs { first: win + 2, count: argc }, win, win))
            }
            Op::CallGlobal => {
                let (argc, win) = (usize::from(w.a()), y);
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.global_load(a, prepared.global_ic(f.insn), name, false)?;
                st.regs[win] = callee;
                st.regs[win + 1] = Value::Undefined;
                if RECORD {
                    Self::record_call(prepared, f.insn, callee);
                }
                Self::served(budget, self.call_from(a, st, callee, Value::Undefined, Args::Regs { first: win + 2, count: argc }, win, win))
            }
            Op::CallSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                Self::record_call(prepared, f.insn, st.regs[win]);
                let args = self.spread_args(a, st, win + 2, argc)?;
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                Self::served(budget, self.call_from(a, st, callee, this, Args::Values(&args), win, d))
            }
            _ => unreachable!("a call"),
        }
    }

    /// Constructions through the frames, and the calls the engine makes for the code.
    #[cfg_attr(not(debug_assertions), expect(clippy::inline_always, reason = "one copy per instruction is the point: OP is a constant in each"))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn step_construct<'scope, const OP: u16>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        prepared: &ExecutionData,
        w: Insn,
        budget: &mut Budget<'_>,
    ) -> Result<Option<Flow<'scope>>, Error> {
        let op = const { Self::op_of(OP) };
        let f = *st.f();
        let (d, y) = (f.base + usize::from(w.d()), f.base + usize::from(w.b()));
        let flow = match op {
            Op::Construct | Op::ConstructSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                if op == Op::Construct {
                    Self::record_call(prepared, f.insn, st.regs[win]);
                }
                let spread = if op == Op::ConstructSpread { Some(self.spread_args(a, st, win + 2, argc)?) } else { None };
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                let args = spread.as_deref().map_or(Args::Regs { first: win + 2, count: argc }, Args::Values);
                Self::served(budget, self.construct_from(a, st, callee, args, new_target, win, d))
            }
            Op::ConstructForward => {
                let win = y;
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                let args = f.args(&st.side);
                Self::served(budget, self.construct_from(a, st, callee, Args::Values(&args), new_target, win, d))
            }
            Op::CallJsRuntime => {
                let (argc, win) = (usize::from(w.a()), y);
                let list = st.regs[win..win + argc].to_vec();
                let arg = |i: usize| list.get(i).copied().unwrap_or_default();
                match u8::try_from(w.d()).ok().and_then(NativeContextIndex::from_u8) {
                    Some(NativeContextIndex::ReflectApply) => {
                        let args = a.list_from_array_like(arg(2))?;
                        Self::served(budget, self.call_from(a, st, arg(0), arg(1), Args::Values(&args), win, win))
                    }
                    Some(NativeContextIndex::ReflectConstruct) => {
                        let args = a.list_from_array_like(arg(1))?;
                        let new_target = if list.len() > 2 { arg(2) } else { arg(0) };
                        Self::served(budget, self.construct_from(a, st, arg(0), Args::Values(&args), new_target, win, win))
                    }
                    _ => Err(a.throw(ErrorKind::Type, "unsupported native context function")),
                }
            }
            _ => return Ok(None),
        };
        flow.map(Some)
    }

    /// A loop back-edge: the interrupt and budget check.
    /// Call feedback (Discussion #153, 6d).
    #[inline]
    fn record_call(prepared: &ExecutionData, pc: usize, callee: Value<'_>) {
        if let Some(ic) = prepared.call_ic(pc) {
            ic.record(callee);
        }
    }

    /// A loop instruction took its back edge: the counter tier-up reads.
    #[inline]
    fn count_loop(prepared: &ExecutionData, pc: usize) -> u32 {
        let c = prepared.loop_counter(pc);
        let n = c.get().saturating_add(1);
        c.set(n);
        n
    }

    fn back_edge<'scope>(&self, a: &mut Scope<'scope, '_>, budget: &mut Budget<'_>) -> Flow<'scope> {
        match self.halts(a, budget) {
            Halt::Pause => Flow::Pause,
            Halt::Collected => Flow::Frame,
            Halt::Go => Flow::Next,
        }
    }

    /// The caller uses nothing it had once this returns, but for what the registers hold: a `valueOf` can be collected in.
    fn binary<'scope>(a: &mut Scope<'scope, '_>, op: BinaryOp, l: Value<'scope>, r: Value<'scope>) -> Result<Value<'scope>, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y).into()),
            _ => a.binary_safe(op, l, r),
        }
    }

    /// As [`Self::binary`].
    fn compare<'scope>(a: &mut Scope<'scope, '_>, op: CompareOp, l: Value<'scope>, r: Value<'scope>) -> Result<bool, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y)),
            _ => a.compare_safe(op, l, r),
        }
    }

    /// The 16-bit immediate of a compare-and-branch, as a number.
    fn imm<'scope>(w: Insn) -> Value<'scope> {
        Value::Number(f64::from(w.b().cast_signed()))
    }

    fn context<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>) -> Result<j8framework::JsEnv<'scope>, Error> {
        v.as_context().ok_or_else(|| a.throw(ErrorKind::Reference, "no context"))
    }

    fn with_shape(&self) -> ShapeId {
        self.with_shape.get().unwrap_or_else(|| {
            let id = ShapeId(u32::try_from(self.context_shapes.push(ContextShape { kind: ContextKind::With, names: alloc::boxed::Box::new([]) })).expect("fewer than 2^32 context shapes"));
            self.with_shape.set(Some(id));
            id
        })
    }

    /// The value of pool constant `k`; a constant that is not a JS value (a class, declarations…) is its own index.
    pub(crate) fn pool_value<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, k: usize) -> Value<'scope> {
        let slot = u32::try_from(k).unwrap_or(u32::MAX);
        let strings = || loaded.constant_strings(a);
        match loaded.body().code.constants.get(k) {
            Some(Constant::String(s)) => a.constant_string(strings(), slot, s).into(),
            Some(Constant::Utf16(u)) => a.constant_units(strings(), slot, u).into(),
            Some(c @ (Constant::Number(_) | Constant::BigInt(_) | Constant::AsyncIteratorSymbol)) => Self::constant(a, c),
            _ => Value::Number(k as f64),
        }
    }

    /// The caller uses nothing it had once this returns, but for what the registers hold: a setter can be collected in.
    pub(super) fn set_named<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        let Some(o) = obj.as_object() else {
            ic.note_run();
            return a.put_named_safe(obj, name, v, strict);
        };
        if !ic.set(a.mc, o, v, true) {
            ic.note_run();
            let before = ic::Before::from(o);
            let generation = a.mc.generation();
            a.put_named_safe(obj, name, v, strict)?;
            if a.mc.generation() == generation {
                ic.fill_set(a.mc, o, name, before, true);
            }
        }
        Ok(())
    }

    pub(super) fn define_named<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, o: j8framework::JsObject<'scope>, name: &str, v: Value<'scope>) -> Result<(), Error> {
        if !ic.set(a.mc, o, v, false) {
            ic.note_run();
            let before = ic::Before::from(o);
            a.define(o, name, Property::data(v))?;
            ic.fill_set(a.mc, o, name, before, false);
        }
        Ok(())
    }

    /// The caller uses nothing it had once this returns, but for what the registers hold: a getter can be collected in.
    pub(super) fn get_named<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        let before = a.mc.generation();
        Ok(match obj.kind() {
            ValueKind::Object(ob) => match ic.get(ob) {
                Some(v) => v,
                None => {
                    ic.note_run();
                    let v = a.get_named_safe(obj, name)?;
                    if a.mc.generation() == before {
                        ic.fill_get(a.mc, ob, name);
                    }
                    v
                }
            },
            ValueKind::String(s) if name == "length" => {
                ic.note_length();
                f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX)).into()
            }
            ValueKind::String(_) => match ic.string_value(a.context.string_proto) {
                Some(v) => v,
                None => {
                    ic.note_run();
                    let v = a.get_named_safe(obj, name)?;
                    if a.mc.generation() == before {
                        ic.fill_primitive(a.mc, a.context.string_proto, name);
                    }
                    v
                }
            },
            _ => {
                ic.note_run();
                a.get_named_safe(obj, name)?
            }
        })
    }

    /// The private name an instruction has in a register: the compiler puts nothing else there.
    fn private_name(key: Value<'_>) -> JsSymbol<'_> {
        Scope::private_key(key).expect("a private name")
    }

    pub(super) fn get_private<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        let key = Self::private_name(key);
        let o = obj.as_object();
        if let Some(v) = o.and_then(|o| ic.get_private(o, key)) {
            return Ok(v);
        }
        ic.note_run();
        if let Some(o) = o {
            ic.fill_private(a.mc, o, key, None);
        }
        a.private_get(obj, key)
    }

    pub(super) fn has_private<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        let key = Self::private_name(key);
        if let Some(o) = obj.as_object() {
            if ic.get_private(o, key).is_some() {
                return Ok(true);
            }
            ic.fill_private(a.mc, o, key, None);
        }
        ic.note_run();
        a.private_has(obj, key)
    }

    pub(super) fn set_private<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> Result<(), Error> {
        let key = Self::private_name(key);
        if let Some(o) = obj.as_object() {
            if ic.set_private(a.mc, o, key, v) {
                return Ok(());
            }
            ic.fill_private(a.mc, o, key, None);
        }
        ic.note_run();
        a.private_set(obj, key, v)
    }

    pub(super) fn define_private<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, key: Value<'scope>, v: Value<'scope>) -> Result<(), Error> {
        let key = Self::private_name(key);
        let o = obj.as_object();
        if o.is_some_and(|o| ic.set_private(a.mc, o, key, v)) {
            return Ok(());
        }
        ic.note_run();
        let before = o.map(ic::Before::from);
        a.private_define(obj, key, Property::data(v))?;
        if let Some(o) = o {
            ic.fill_private(a.mc, o, key, before);
        }
        Ok(())
    }

    /// Defines `v` under `key` in what a literal or a class makes; `named`: `v`, a function, takes its name from it.
    pub(crate) fn define_literal<'scope>(a: &mut Scope<'scope, '_>, target: Value<'scope>, key: Value<'scope>, v: Value<'scope>, named: bool) -> Result<(), Error> {
        if named && let Some(f) = v.as_object() {
            a.name_anonymous(f, key, None)?;
        }
        if let Some(o) = target.as_object() {
            a.define_keyed(o, key, Property::data(v))?;
        }
        Ok(())
    }

    pub(crate) fn array_literal<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, k: usize) -> Result<Value<'scope>, Error> {
        let Some(Constant::Array(b)) = loaded.body().code.constants.get(k) else { unreachable!("an array boilerplate") };
        if !b.elements.iter().any(|e| matches!(e, Some(LiteralValue::Hole))) {
            let items = b.elements.iter().map(|e| e.as_ref().map_or(Value::Undefined, |v| Self::literal(a, v))).collect();
            return Ok(a.array(items).into());
        }
        let arr = a.array(Vec::new());
        for (i, e) in b.elements.iter().enumerate() {
            if let Some(v) = e.as_ref().filter(|e| **e != LiteralValue::Hole) {
                let v = Self::literal(a, v);
                a.define_keyed(arr, Value::Number(i as f64), Property::data(v))?;
            }
        }
        a.put_named(arr.into(), "length", Value::Number(b.elements.len() as f64), true)?;
        Ok(arr.into())
    }

    fn template_object<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, func: FuncId, k: usize) -> Result<j8framework::JsObject<'scope>, Error> {
        let key = (func.0, u32::try_from(k).unwrap_or(u32::MAX));
        if let Some(t) = a.context.templates.get().get(&key).copied() {
            return Ok(t);
        }
        let Some(Constant::Template(t)) = loaded.body().code.constants.get(k) else { unreachable!("a template description") };
        let cooked: Vec<Value<'scope>> = t.cooked.iter().map(|c| c.as_ref().map_or(Value::Undefined, |s| a.name_string(s).into())).collect();
        let raw: Vec<Value<'scope>> = t.raw.iter().map(|s| a.string(s).into()).collect();
        let cooked = a.array(cooked);
        let raw = a.array(raw);
        a.set_integrity_level(raw, j8framework::Integrity::Frozen)?;
        cooked.define(a.mc, "raw", Property::fixed(raw.into()));
        a.set_integrity_level(cooked, j8framework::Integrity::Frozen)?;
        a.context.templates.update(a.mc, |m| {
            let mut m = m.clone();
            m.insert(key, cooked);
            m
        });
        Ok(cooked)
    }

    /// The arguments `first…first + argc`, the last one spread, which can be collected in.
    fn spread_args<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, first: usize, argc: usize) -> Result<Vec<Value<'scope>>, Error> {
        let last = first + argc - 1;
        let spread = st.regs[last];
        if spread.is_nullish() {
            return Err(self.not_spread(a, spread));
        }
        let mut more = a.spread(spread, true)?;
        more.splice(..0, st.regs[first..last].iter().copied());
        Ok(more)
    }
}

impl Executor<'_> {
    /// The operation of code `code`, at compile time.
    const fn op_of(code: u16) -> Op {
        match Op::from_code(code) {
            Some(op) => op,
            None => panic!("an operation code"),
        }
    }
}

/// One instruction's handler, chosen when the function is prepared (direct threading): `step_op` for its operation and
/// tier, or [`unsupported`]. It gets the running frame's code, the step it runs, and the frame's registers.
pub(crate) type Handler =
    for<'p, 'scope, 'x, 'b> fn(&Executor<'p>, &mut Scope<'scope, 'x>, &mut State<'scope>, &Loaded, &ExecutionData, *const Step, &mut Budget<'b>, *mut Value<'scope>) -> Result<Flow<'scope>, Error>;

/// An instruction and its handler.
pub(crate) struct Step {
    handler: Cell<Handler>,
    insn: Insn,
}

/// Which handlers a function's steps have.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mode {
    /// The handlers record type histories. Only a tier reads them.
    pub(crate) record: bool,
    /// The common cases have handlers of their own. They look at no breakpoint, so not while a debugger waits for something.
    pub(crate) quick: bool,
}

impl Step {
    /// The steps of `code`, and one more that ends code that runs past its end.
    pub(crate) fn all(code: &j8bytecode::Code, registers: usize, mode: Mode) -> Box<[Self]> {
        let n = code.insns.len();
        let steps = code.insns.iter().enumerate().map(|(at, &insn)| Self { handler: Cell::new(Self::choose(insn, at, n, registers, mode)), insn });
        steps.chain([Self { handler: Cell::new(past_end), insn: Insn::from_bits(u64::MAX) }]).collect()
    }

    /// Gives every one of `steps` its handler for `mode`.
    pub(crate) fn set_mode(steps: &[Self], registers: usize, mode: Mode) {
        let n = steps.len() - 1;
        for (at, s) in steps[..n].iter().enumerate() {
            s.handler.set(Self::choose(s.insn, at, n, registers, mode));
        }
    }

    #[cfg_attr(not(tail_calls), expect(unused_variables, reason = "only tail calls have quick handlers"))]
    fn choose(w: Insn, at: usize, n: usize, registers: usize, mode: Mode) -> Handler {
        #[cfg(tail_calls)]
        if mode.quick
            && let Some(h) = w.op().and_then(|op| quick::of(op, mode.record))
            && quick::fits(w, at, n, registers)
        {
            return h;
        }
        handler_of(w, mode.record)
    }

    /// Whether the instructions of `code` with a common case name only registers and places it has.
    #[cfg(not(tail_calls))]
    pub(crate) fn fit(code: &j8bytecode::Code, registers: usize) -> bool {
        let n = code.insns.len();
        code.insns.iter().enumerate().all(|(at, &w)| quick::runs(w, at, n, registers))
    }

    /// Runs what can be run in its common case from step `at` on: the step that is for its handler, or `None` when
    /// another frame runs now.
    ///
    /// # Safety
    /// `at` is a step of `loaded`, the code of the running frame, whose registers are at `regs`, and `fits` holds.
    #[cfg(not(tail_calls))]
    #[inline]
    pub(crate) unsafe fn ahead<'scope>(
        exe: &Executor<'_>,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        at: usize,
        budget: &mut Budget<'_>,
        regs: *mut Value<'scope>,
    ) -> Option<*const Self> {
        let prepared = loaded.prepared();
        let at = quick::At { loaded, prepared, pc: prepared.step(at), regs };
        unsafe { if prepared.mode.get().record { quick::run::<true>(exe, a, st, at, budget) } else { quick::run::<false>(exe, a, st, at, budget) } }
    }

    pub(crate) fn handler(&self) -> Handler {
        self.handler.get()
    }

    /// Has step `at` of `prepared` record no more; what goes round a loop still asks the tier.
    #[cold]
    #[inline(never)]
    fn settle(prepared: &ExecutionData, at: usize) {
        let s = &prepared.steps[at];
        s.handler.set(Self::choose(s.insn, at, prepared.steps.len() - 1, prepared.registers, Mode { record: false, ..prepared.mode.get() }));
    }

    /// Notes in the running frame that `step` runs, the one after it next.
    ///
    /// # Safety
    /// `step` is one of `prepared`'s, the code of the running frame.
    #[inline]
    unsafe fn enter(step: *const Self, prepared: &ExecutionData, st: &mut State<'_>) -> Insn {
        let at = unsafe { step.offset_from_unsigned(prepared.steps.as_ptr()) };
        let f = st.f_mut();
        f.insn = at;
        f.pc = at + 1;
        unsafe { (*step).insn }
    }
}

/// Runs one instruction; with tail calls (nightly) it then jumps straight to the next instruction's handler, in the
/// same frame or in the one a call or a return made the running one, so every handler ends in its own indirect jump.
/// Anything else (a check that is due, a collection, a breakpoint, the end of the code) goes back to
/// [`Executor::run`].
#[cfg_attr(not(tail_calls), expect(unused_variables, reason = "the loop goes on to the next step"))]
fn handler<'scope, const OP: u16, const RECORD: bool>(
    exe: &Executor<'_>,
    a: &mut Scope<'scope, '_>,
    st: &mut State<'scope>,
    loaded: &Loaded,
    prepared: &ExecutionData,
    pc: *const Step,
    budget: &mut Budget<'_>,
    _: *mut Value<'scope>,
) -> Result<Flow<'scope>, Error> {
    // SAFETY: every caller passes a step of the running frame's code
    let w = unsafe { Step::enter(pc, prepared, st) };
    let generation = a.mc.generation();
    // Calls apart: code recurses through them, and in a build that does not optimize `step_op` is a frame more
    let flow = if const { matches!(Executor::op_of(OP), Op::Call | Op::CallNamed | Op::CallGlobal | Op::CallSpread) } {
        exe.step_call::<OP, RECORD>(a, st, loaded, prepared, w, budget)?
    } else {
        exe.step_op::<OP, RECORD>(a, st, loaded, prepared, w, budget)?
    };
    #[cfg(tail_calls)]
    if matches!(flow, Flow::Next) && a.mc.generation() == generation {
        let at = st.f().pc;
        if at < prepared.steps.len() && !exe.attends(prepared, at) {
            budget.tick -= 1;
            let (pc, regs) = (prepared.step(at), st.window());
            // SAFETY: `at` is a step
            let h = unsafe { (*pc).handler() };
            tail!(h(exe, a, st, loaded, prepared, pc, budget, regs));
        }
        // The frame that runs may be another than the one `run` began this with
        return Ok(Flow::Switched);
    }
    #[cfg(tail_calls)]
    if matches!(flow, Flow::Switched) && a.mc.generation() == generation && !exe.watched() && exe.owed.get() == 0 && budget.runs_on() {
        // What `run` does for a frame when no check is due
        // SAFETY: a running frame's code is alive, and stays where it is until the next collection
        let mut loaded: &Loaded = unsafe { st.f().loaded.get() };
        a.switch_realm(loaded.realm);
        if exe.tiering.get() && st.f().pc == 0 {
            if exe.tier_enter(a, st, budget)? {
                return Ok(Flow::Frame);
            }
            // SAFETY: as above; it may have collected
            loaded = unsafe { st.f().loaded.get() };
        }
        let prepared = loaded.prepared();
        prepared.set_mode(exe.mode());
        let at = st.f().pc;
        if at < prepared.steps.len() {
            budget.tick -= 1;
            let (pc, regs) = (prepared.step(at), st.window());
            // SAFETY: `at` is a step
            let h = unsafe { (*pc).handler() };
            tail!(h(exe, a, st, loaded, prepared, pc, budget, regs));
        }
    }
    Ok(flow)
}

/// An instruction the interpreter does not run: an invalid code, or an operation only compiled code has.
#[cold]
fn unsupported<'scope>(
    _: &Executor<'_>,
    a: &mut Scope<'scope, '_>,
    st: &mut State<'scope>,
    _: &Loaded,
    prepared: &ExecutionData,
    pc: *const Step,
    _: &mut Budget<'_>,
    _: *mut Value<'scope>,
) -> Result<Flow<'scope>, Error> {
    // SAFETY: every caller passes a step of the running frame's code
    Err(match unsafe { Step::enter(pc, prepared, st) }.op() {
        Some(op) => a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", op.spec().mnemonic())),
        None => a.throw(ErrorKind::Syntax, "an invalid instruction"),
    })
}

/// The step after the last instruction.
#[cold]
fn past_end<'scope>(
    _: &Executor<'_>,
    a: &mut Scope<'scope, '_>,
    st: &mut State<'scope>,
    _: &Loaded,
    prepared: &ExecutionData,
    pc: *const Step,
    _: &mut Budget<'_>,
    _: *mut Value<'scope>,
) -> Result<Flow<'scope>, Error> {
    // SAFETY: every caller passes a step of the running frame's code
    unsafe { Step::enter(pc, prepared, st) };
    Err(a.throw(ErrorKind::Syntax, "ran past the end of the code"))
}

const CODES: usize = 1 << 12;

/// The handlers by operation code: generic and guarded instructions record their type history.
static RECORDING: JumpTable<Handler, CODES> = JumpTable::filled(unsupported as Handler)
    .with(Op::Mov.code() as usize, handler::<{ Op::Mov.code() }, true>)
    .with(Op::LoadInt.code() as usize, handler::<{ Op::LoadInt.code() }, true>)
    .with(Op::LoadConst.code() as usize, handler::<{ Op::LoadConst.code() }, true>)
    .with(Op::LoadUndefined.code() as usize, handler::<{ Op::LoadUndefined.code() }, true>)
    .with(Op::LoadNull.code() as usize, handler::<{ Op::LoadNull.code() }, true>)
    .with(Op::LoadTrue.code() as usize, handler::<{ Op::LoadTrue.code() }, true>)
    .with(Op::LoadFalse.code() as usize, handler::<{ Op::LoadFalse.code() }, true>)
    .with(Op::LoadHole.code() as usize, handler::<{ Op::LoadHole.code() }, true>)
    .with(Op::Add.code() as usize, handler::<{ Op::Add.code() }, true>)
    .with(Op::Sub.code() as usize, handler::<{ Op::Sub.code() }, true>)
    .with(Op::Mul.code() as usize, handler::<{ Op::Mul.code() }, true>)
    .with(Op::Div.code() as usize, handler::<{ Op::Div.code() }, true>)
    .with(Op::Mod.code() as usize, handler::<{ Op::Mod.code() }, true>)
    .with(Op::Exp.code() as usize, handler::<{ Op::Exp.code() }, true>)
    .with(Op::And.code() as usize, handler::<{ Op::And.code() }, true>)
    .with(Op::Or.code() as usize, handler::<{ Op::Or.code() }, true>)
    .with(Op::Xor.code() as usize, handler::<{ Op::Xor.code() }, true>)
    .with(Op::Shl.code() as usize, handler::<{ Op::Shl.code() }, true>)
    .with(Op::Sar.code() as usize, handler::<{ Op::Sar.code() }, true>)
    .with(Op::Shr.code() as usize, handler::<{ Op::Shr.code() }, true>)
    .with(Op::AddImm.code() as usize, handler::<{ Op::AddImm.code() }, true>)
    .with(Op::AndImm.code() as usize, handler::<{ Op::AndImm.code() }, true>)
    .with(Op::OrImm.code() as usize, handler::<{ Op::OrImm.code() }, true>)
    .with(Op::XorImm.code() as usize, handler::<{ Op::XorImm.code() }, true>)
    .with(Op::ShlImm.code() as usize, handler::<{ Op::ShlImm.code() }, true>)
    .with(Op::SarImm.code() as usize, handler::<{ Op::SarImm.code() }, true>)
    .with(Op::ShrImm.code() as usize, handler::<{ Op::ShrImm.code() }, true>)
    .with(Op::Neg.code() as usize, handler::<{ Op::Neg.code() }, true>)
    .with(Op::Not.code() as usize, handler::<{ Op::Not.code() }, true>)
    .with(Op::Seq.code() as usize, handler::<{ Op::Seq.code() }, true>)
    .with(Op::Sne.code() as usize, handler::<{ Op::Sne.code() }, true>)
    .with(Op::LooseEq.code() as usize, handler::<{ Op::LooseEq.code() }, true>)
    .with(Op::Slt.code() as usize, handler::<{ Op::Slt.code() }, true>)
    .with(Op::Sle.code() as usize, handler::<{ Op::Sle.code() }, true>)
    .with(Op::Sgt.code() as usize, handler::<{ Op::Sgt.code() }, true>)
    .with(Op::Sge.code() as usize, handler::<{ Op::Sge.code() }, true>)
    .with(Op::Jump.code() as usize, handler::<{ Op::Jump.code() }, true>)
    .with(Op::JumpLong.code() as usize, handler::<{ Op::JumpLong.code() }, true>)
    .with(Op::JumpLoop.code() as usize, handler::<{ Op::JumpLoop.code() }, true>)
    .with(Op::LoopInc.code() as usize, handler::<{ Op::LoopInc.code() }, true>)
    .with(Op::JumpIfEq.code() as usize, handler::<{ Op::JumpIfEq.code() }, true>)
    .with(Op::JumpIfNe.code() as usize, handler::<{ Op::JumpIfNe.code() }, true>)
    .with(Op::JumpIfLt.code() as usize, handler::<{ Op::JumpIfLt.code() }, true>)
    .with(Op::JumpIfLe.code() as usize, handler::<{ Op::JumpIfLe.code() }, true>)
    .with(Op::JumpIfGt.code() as usize, handler::<{ Op::JumpIfGt.code() }, true>)
    .with(Op::JumpIfGe.code() as usize, handler::<{ Op::JumpIfGe.code() }, true>)
    .with(Op::JumpIfEqImm.code() as usize, handler::<{ Op::JumpIfEqImm.code() }, true>)
    .with(Op::JumpIfNeImm.code() as usize, handler::<{ Op::JumpIfNeImm.code() }, true>)
    .with(Op::JumpIfLtImm.code() as usize, handler::<{ Op::JumpIfLtImm.code() }, true>)
    .with(Op::JumpIfLeImm.code() as usize, handler::<{ Op::JumpIfLeImm.code() }, true>)
    .with(Op::JumpIfGtImm.code() as usize, handler::<{ Op::JumpIfGtImm.code() }, true>)
    .with(Op::JumpIfGeImm.code() as usize, handler::<{ Op::JumpIfGeImm.code() }, true>)
    .with(Op::JumpIfNotLt.code() as usize, handler::<{ Op::JumpIfNotLt.code() }, true>)
    .with(Op::JumpIfNotLe.code() as usize, handler::<{ Op::JumpIfNotLe.code() }, true>)
    .with(Op::JumpIfNotGt.code() as usize, handler::<{ Op::JumpIfNotGt.code() }, true>)
    .with(Op::JumpIfNotGe.code() as usize, handler::<{ Op::JumpIfNotGe.code() }, true>)
    .with(Op::JumpIfNotLtImm.code() as usize, handler::<{ Op::JumpIfNotLtImm.code() }, true>)
    .with(Op::JumpIfNotLeImm.code() as usize, handler::<{ Op::JumpIfNotLeImm.code() }, true>)
    .with(Op::JumpIfNotGtImm.code() as usize, handler::<{ Op::JumpIfNotGtImm.code() }, true>)
    .with(Op::JumpIfNotGeImm.code() as usize, handler::<{ Op::JumpIfNotGeImm.code() }, true>)
    .with(Op::JumpTable.code() as usize, handler::<{ Op::JumpTable.code() }, true>)
    .with(Op::Return.code() as usize, handler::<{ Op::Return.code() }, true>)
    .with(Op::Debugger.code() as usize, handler::<{ Op::Debugger.code() }, true>)
    .with(Op::Unreachable.code() as usize, handler::<{ Op::Unreachable.code() }, true>)
    .with(Op::Abort.code() as usize, handler::<{ Op::Abort.code() }, true>)
    .with(Op::NewClosure.code() as usize, handler::<{ Op::NewClosure.code() }, true>)
    .with(Op::NewObject.code() as usize, handler::<{ Op::NewObject.code() }, true>)
    .with(Op::NewObjectEmpty.code() as usize, handler::<{ Op::NewObjectEmpty.code() }, true>)
    .with(Op::NewArray.code() as usize, handler::<{ Op::NewArray.code() }, true>)
    .with(Op::NewArrayEmpty.code() as usize, handler::<{ Op::NewArrayEmpty.code() }, true>)
    .with(Op::NewRegExp.code() as usize, handler::<{ Op::NewRegExp.code() }, true>)
    .with(Op::GetTemplateObject.code() as usize, handler::<{ Op::GetTemplateObject.code() }, true>)
    .with(Op::NewMappedArguments.code() as usize, handler::<{ Op::NewMappedArguments.code() }, true>)
    .with(Op::NewUnmappedArguments.code() as usize, handler::<{ Op::NewUnmappedArguments.code() }, true>)
    .with(Op::NewRestParameter.code() as usize, handler::<{ Op::NewRestParameter.code() }, true>)
    .with(Op::GetNamed.code() as usize, handler::<{ Op::GetNamed.code() }, true>)
    .with(Op::SetNamed.code() as usize, handler::<{ Op::SetNamed.code() }, true>)
    .with(Op::SetNamedSloppy.code() as usize, handler::<{ Op::SetNamedSloppy.code() }, true>)
    .with(Op::DefineNamed.code() as usize, handler::<{ Op::DefineNamed.code() }, true>)
    .with(Op::GetPrivate.code() as usize, handler::<{ Op::GetPrivate.code() }, true>)
    .with(Op::SetPrivate.code() as usize, handler::<{ Op::SetPrivate.code() }, true>)
    .with(Op::DefinePrivate.code() as usize, handler::<{ Op::DefinePrivate.code() }, true>)
    .with(Op::HasPrivate.code() as usize, handler::<{ Op::HasPrivate.code() }, true>)
    .with(Op::GetNamedSuper.code() as usize, handler::<{ Op::GetNamedSuper.code() }, true>)
    .with(Op::GetKeyed.code() as usize, handler::<{ Op::GetKeyed.code() }, true>)
    .with(Op::SetKeyed.code() as usize, handler::<{ Op::SetKeyed.code() }, true>)
    .with(Op::SetKeyedSloppy.code() as usize, handler::<{ Op::SetKeyedSloppy.code() }, true>)
    .with(Op::DefineKeyed.code() as usize, handler::<{ Op::DefineKeyed.code() }, true>)
    .with(Op::DefineInLiteral.code() as usize, handler::<{ Op::DefineInLiteral.code() }, true>)
    .with(Op::SetInArrayLiteral.code() as usize, handler::<{ Op::SetInArrayLiteral.code() }, true>)
    .with(Op::DefineInLiteralNamed.code() as usize, handler::<{ Op::DefineInLiteralNamed.code() }, true>)
    .with(Op::DefineKeyedNamed.code() as usize, handler::<{ Op::DefineKeyedNamed.code() }, true>)
    .with(Op::DeleteStrict.code() as usize, handler::<{ Op::DeleteStrict.code() }, true>)
    .with(Op::DeleteSloppy.code() as usize, handler::<{ Op::DeleteSloppy.code() }, true>)
    .with(Op::In.code() as usize, handler::<{ Op::In.code() }, true>)
    .with(Op::InstanceOf.code() as usize, handler::<{ Op::InstanceOf.code() }, true>)
    .with(Op::LoadGlobal.code() as usize, handler::<{ Op::LoadGlobal.code() }, true>)
    .with(Op::LoadGlobalTypeof.code() as usize, handler::<{ Op::LoadGlobalTypeof.code() }, true>)
    .with(Op::StoreGlobal.code() as usize, handler::<{ Op::StoreGlobal.code() }, true>)
    .with(Op::StoreGlobalSloppy.code() as usize, handler::<{ Op::StoreGlobalSloppy.code() }, true>)
    .with(Op::LoadLookup.code() as usize, handler::<{ Op::LoadLookup.code() }, true>)
    .with(Op::LoadLookupTypeof.code() as usize, handler::<{ Op::LoadLookupTypeof.code() }, true>)
    .with(Op::StoreLookupStrict.code() as usize, handler::<{ Op::StoreLookupStrict.code() }, true>)
    .with(Op::StoreLookupSloppy.code() as usize, handler::<{ Op::StoreLookupSloppy.code() }, true>)
    .with(Op::StoreLookupHoisting.code() as usize, handler::<{ Op::StoreLookupHoisting.code() }, true>)
    .with(Op::InitializeLookupThis.code() as usize, handler::<{ Op::InitializeLookupThis.code() }, true>)
    .with(Op::DeleteLookup.code() as usize, handler::<{ Op::DeleteLookup.code() }, true>)
    .with(Op::LoadModule.code() as usize, handler::<{ Op::LoadModule.code() }, true>)
    .with(Op::StoreModule.code() as usize, handler::<{ Op::StoreModule.code() }, true>)
    .with(Op::LoadContext.code() as usize, handler::<{ Op::LoadContext.code() }, true>)
    .with(Op::StoreContext.code() as usize, handler::<{ Op::StoreContext.code() }, true>)
    .with(Op::ContextUp.code() as usize, handler::<{ Op::ContextUp.code() }, true>)
    .with(Op::NewFunctionContext.code() as usize, handler::<{ Op::NewFunctionContext.code() }, true>)
    .with(Op::NewBlockContext.code() as usize, handler::<{ Op::NewBlockContext.code() }, true>)
    .with(Op::NewCatchContext.code() as usize, handler::<{ Op::NewCatchContext.code() }, true>)
    .with(Op::NewWithContext.code() as usize, handler::<{ Op::NewWithContext.code() }, true>)
    .with(Op::ContextOf.code() as usize, handler::<{ Op::ContextOf.code() }, true>)
    .with(Op::LoadNewTarget.code() as usize, handler::<{ Op::LoadNewTarget.code() }, true>)
    .with(Op::CheckHole.code() as usize, handler::<{ Op::CheckHole.code() }, true>)
    .with(Op::CheckSuperCalled.code() as usize, handler::<{ Op::CheckSuperCalled.code() }, true>)
    .with(Op::CheckSuperNotCalled.code() as usize, handler::<{ Op::CheckSuperNotCalled.code() }, true>)
    .with(Op::CheckSuperConstructor.code() as usize, handler::<{ Op::CheckSuperConstructor.code() }, true>)
    .with(Op::TypeOf.code() as usize, handler::<{ Op::TypeOf.code() }, true>)
    .with(Op::TestTypeOf.code() as usize, handler::<{ Op::TestTypeOf.code() }, true>)
    .with(Op::TestNull.code() as usize, handler::<{ Op::TestNull.code() }, true>)
    .with(Op::TestUndefined.code() as usize, handler::<{ Op::TestUndefined.code() }, true>)
    .with(Op::TestUndetectable.code() as usize, handler::<{ Op::TestUndetectable.code() }, true>)
    .with(Op::ToBoolean.code() as usize, handler::<{ Op::ToBoolean.code() }, true>)
    .with(Op::LogicalNot.code() as usize, handler::<{ Op::LogicalNot.code() }, true>)
    .with(Op::ToNumber.code() as usize, handler::<{ Op::ToNumber.code() }, true>)
    .with(Op::ToNumeric.code() as usize, handler::<{ Op::ToNumeric.code() }, true>)
    .with(Op::ToString.code() as usize, handler::<{ Op::ToString.code() }, true>)
    .with(Op::ToName.code() as usize, handler::<{ Op::ToName.code() }, true>)
    .with(Op::ToObject.code() as usize, handler::<{ Op::ToObject.code() }, true>)
    .with(Op::JumpIfTrue.code() as usize, handler::<{ Op::JumpIfTrue.code() }, true>)
    .with(Op::JumpIfFalse.code() as usize, handler::<{ Op::JumpIfFalse.code() }, true>)
    .with(Op::JumpIfUndefined.code() as usize, handler::<{ Op::JumpIfUndefined.code() }, true>)
    .with(Op::JumpIfNotUndefined.code() as usize, handler::<{ Op::JumpIfNotUndefined.code() }, true>)
    .with(Op::JumpIfNull.code() as usize, handler::<{ Op::JumpIfNull.code() }, true>)
    .with(Op::JumpIfNotNull.code() as usize, handler::<{ Op::JumpIfNotNull.code() }, true>)
    .with(Op::JumpIfNullish.code() as usize, handler::<{ Op::JumpIfNullish.code() }, true>)
    .with(Op::JumpIfNotNullish.code() as usize, handler::<{ Op::JumpIfNotNullish.code() }, true>)
    .with(Op::JumpIfReceiver.code() as usize, handler::<{ Op::JumpIfReceiver.code() }, true>)
    .with(Op::Call.code() as usize, handler::<{ Op::Call.code() }, true>)
    .with(Op::CallNamed.code() as usize, handler::<{ Op::CallNamed.code() }, true>)
    .with(Op::CallGlobal.code() as usize, handler::<{ Op::CallGlobal.code() }, true>)
    .with(Op::CallSpread.code() as usize, handler::<{ Op::CallSpread.code() }, true>)
    .with(Op::Construct.code() as usize, handler::<{ Op::Construct.code() }, true>)
    .with(Op::ConstructSpread.code() as usize, handler::<{ Op::ConstructSpread.code() }, true>)
    .with(Op::ConstructForward.code() as usize, handler::<{ Op::ConstructForward.code() }, true>)
    .with(Op::FindConstructor.code() as usize, handler::<{ Op::FindConstructor.code() }, true>)
    .with(Op::CallRuntime.code() as usize, handler::<{ Op::CallRuntime.code() }, true>)
    .with(Op::CallIntrinsic.code() as usize, handler::<{ Op::CallIntrinsic.code() }, true>)
    .with(Op::CallJsRuntime.code() as usize, handler::<{ Op::CallJsRuntime.code() }, true>)
    .with(Op::GetIterator.code() as usize, handler::<{ Op::GetIterator.code() }, true>)
    .with(Op::ForInEnumerate.code() as usize, handler::<{ Op::ForInEnumerate.code() }, true>)
    .with(Op::ForInPrepare.code() as usize, handler::<{ Op::ForInPrepare.code() }, true>)
    .with(Op::ForInNext.code() as usize, handler::<{ Op::ForInNext.code() }, true>)
    .with(Op::JumpIfForInDone.code() as usize, handler::<{ Op::JumpIfForInDone.code() }, true>)
    .with(Op::SuspendGenerator.code() as usize, handler::<{ Op::SuspendGenerator.code() }, true>)
    .with(Op::ResumeGenerator.code() as usize, handler::<{ Op::ResumeGenerator.code() }, true>)
    .with(Op::GeneratorSwitch.code() as usize, handler::<{ Op::GeneratorSwitch.code() }, true>)
    .with(Op::Throw.code() as usize, handler::<{ Op::Throw.code() }, true>)
    .with(Op::ReThrow.code() as usize, handler::<{ Op::ReThrow.code() }, true>)
    .with(Op::SwapPendingMessage.code() as usize, handler::<{ Op::SwapPendingMessage.code() }, true>);

/// The handlers of raw instructions: no feedback.
static RAW: JumpTable<Handler, CODES> = JumpTable::filled(unsupported as Handler)
    .with(Op::Mov.code() as usize, handler::<{ Op::Mov.code() }, false>)
    .with(Op::LoadInt.code() as usize, handler::<{ Op::LoadInt.code() }, false>)
    .with(Op::LoadConst.code() as usize, handler::<{ Op::LoadConst.code() }, false>)
    .with(Op::LoadUndefined.code() as usize, handler::<{ Op::LoadUndefined.code() }, false>)
    .with(Op::LoadNull.code() as usize, handler::<{ Op::LoadNull.code() }, false>)
    .with(Op::LoadTrue.code() as usize, handler::<{ Op::LoadTrue.code() }, false>)
    .with(Op::LoadFalse.code() as usize, handler::<{ Op::LoadFalse.code() }, false>)
    .with(Op::LoadHole.code() as usize, handler::<{ Op::LoadHole.code() }, false>)
    .with(Op::Add.code() as usize, handler::<{ Op::Add.code() }, false>)
    .with(Op::Sub.code() as usize, handler::<{ Op::Sub.code() }, false>)
    .with(Op::Mul.code() as usize, handler::<{ Op::Mul.code() }, false>)
    .with(Op::Div.code() as usize, handler::<{ Op::Div.code() }, false>)
    .with(Op::Mod.code() as usize, handler::<{ Op::Mod.code() }, false>)
    .with(Op::Exp.code() as usize, handler::<{ Op::Exp.code() }, false>)
    .with(Op::And.code() as usize, handler::<{ Op::And.code() }, false>)
    .with(Op::Or.code() as usize, handler::<{ Op::Or.code() }, false>)
    .with(Op::Xor.code() as usize, handler::<{ Op::Xor.code() }, false>)
    .with(Op::Shl.code() as usize, handler::<{ Op::Shl.code() }, false>)
    .with(Op::Sar.code() as usize, handler::<{ Op::Sar.code() }, false>)
    .with(Op::Shr.code() as usize, handler::<{ Op::Shr.code() }, false>)
    .with(Op::AddImm.code() as usize, handler::<{ Op::AddImm.code() }, false>)
    .with(Op::AndImm.code() as usize, handler::<{ Op::AndImm.code() }, false>)
    .with(Op::OrImm.code() as usize, handler::<{ Op::OrImm.code() }, false>)
    .with(Op::XorImm.code() as usize, handler::<{ Op::XorImm.code() }, false>)
    .with(Op::ShlImm.code() as usize, handler::<{ Op::ShlImm.code() }, false>)
    .with(Op::SarImm.code() as usize, handler::<{ Op::SarImm.code() }, false>)
    .with(Op::ShrImm.code() as usize, handler::<{ Op::ShrImm.code() }, false>)
    .with(Op::Neg.code() as usize, handler::<{ Op::Neg.code() }, false>)
    .with(Op::Not.code() as usize, handler::<{ Op::Not.code() }, false>)
    .with(Op::Seq.code() as usize, handler::<{ Op::Seq.code() }, false>)
    .with(Op::Sne.code() as usize, handler::<{ Op::Sne.code() }, false>)
    .with(Op::LooseEq.code() as usize, handler::<{ Op::LooseEq.code() }, false>)
    .with(Op::Slt.code() as usize, handler::<{ Op::Slt.code() }, false>)
    .with(Op::Sle.code() as usize, handler::<{ Op::Sle.code() }, false>)
    .with(Op::Sgt.code() as usize, handler::<{ Op::Sgt.code() }, false>)
    .with(Op::Sge.code() as usize, handler::<{ Op::Sge.code() }, false>)
    .with(Op::Jump.code() as usize, handler::<{ Op::Jump.code() }, false>)
    .with(Op::JumpLong.code() as usize, handler::<{ Op::JumpLong.code() }, false>)
    .with(Op::JumpLoop.code() as usize, handler::<{ Op::JumpLoop.code() }, false>)
    .with(Op::LoopInc.code() as usize, handler::<{ Op::LoopInc.code() }, false>)
    .with(Op::JumpIfEq.code() as usize, handler::<{ Op::JumpIfEq.code() }, false>)
    .with(Op::JumpIfNe.code() as usize, handler::<{ Op::JumpIfNe.code() }, false>)
    .with(Op::JumpIfLt.code() as usize, handler::<{ Op::JumpIfLt.code() }, false>)
    .with(Op::JumpIfLe.code() as usize, handler::<{ Op::JumpIfLe.code() }, false>)
    .with(Op::JumpIfGt.code() as usize, handler::<{ Op::JumpIfGt.code() }, false>)
    .with(Op::JumpIfGe.code() as usize, handler::<{ Op::JumpIfGe.code() }, false>)
    .with(Op::JumpIfEqImm.code() as usize, handler::<{ Op::JumpIfEqImm.code() }, false>)
    .with(Op::JumpIfNeImm.code() as usize, handler::<{ Op::JumpIfNeImm.code() }, false>)
    .with(Op::JumpIfLtImm.code() as usize, handler::<{ Op::JumpIfLtImm.code() }, false>)
    .with(Op::JumpIfLeImm.code() as usize, handler::<{ Op::JumpIfLeImm.code() }, false>)
    .with(Op::JumpIfGtImm.code() as usize, handler::<{ Op::JumpIfGtImm.code() }, false>)
    .with(Op::JumpIfGeImm.code() as usize, handler::<{ Op::JumpIfGeImm.code() }, false>)
    .with(Op::JumpIfNotLt.code() as usize, handler::<{ Op::JumpIfNotLt.code() }, false>)
    .with(Op::JumpIfNotLe.code() as usize, handler::<{ Op::JumpIfNotLe.code() }, false>)
    .with(Op::JumpIfNotGt.code() as usize, handler::<{ Op::JumpIfNotGt.code() }, false>)
    .with(Op::JumpIfNotGe.code() as usize, handler::<{ Op::JumpIfNotGe.code() }, false>)
    .with(Op::JumpIfNotLtImm.code() as usize, handler::<{ Op::JumpIfNotLtImm.code() }, false>)
    .with(Op::JumpIfNotLeImm.code() as usize, handler::<{ Op::JumpIfNotLeImm.code() }, false>)
    .with(Op::JumpIfNotGtImm.code() as usize, handler::<{ Op::JumpIfNotGtImm.code() }, false>)
    .with(Op::JumpIfNotGeImm.code() as usize, handler::<{ Op::JumpIfNotGeImm.code() }, false>)
    .with(Op::JumpTable.code() as usize, handler::<{ Op::JumpTable.code() }, false>)
    .with(Op::Return.code() as usize, handler::<{ Op::Return.code() }, false>)
    .with(Op::Debugger.code() as usize, handler::<{ Op::Debugger.code() }, false>)
    .with(Op::Unreachable.code() as usize, handler::<{ Op::Unreachable.code() }, false>)
    .with(Op::Abort.code() as usize, handler::<{ Op::Abort.code() }, false>)
    .with(Op::NewClosure.code() as usize, handler::<{ Op::NewClosure.code() }, false>)
    .with(Op::NewObject.code() as usize, handler::<{ Op::NewObject.code() }, false>)
    .with(Op::NewObjectEmpty.code() as usize, handler::<{ Op::NewObjectEmpty.code() }, false>)
    .with(Op::NewArray.code() as usize, handler::<{ Op::NewArray.code() }, false>)
    .with(Op::NewArrayEmpty.code() as usize, handler::<{ Op::NewArrayEmpty.code() }, false>)
    .with(Op::NewRegExp.code() as usize, handler::<{ Op::NewRegExp.code() }, false>)
    .with(Op::GetTemplateObject.code() as usize, handler::<{ Op::GetTemplateObject.code() }, false>)
    .with(Op::NewMappedArguments.code() as usize, handler::<{ Op::NewMappedArguments.code() }, false>)
    .with(Op::NewUnmappedArguments.code() as usize, handler::<{ Op::NewUnmappedArguments.code() }, false>)
    .with(Op::NewRestParameter.code() as usize, handler::<{ Op::NewRestParameter.code() }, false>)
    .with(Op::GetNamed.code() as usize, handler::<{ Op::GetNamed.code() }, false>)
    .with(Op::SetNamed.code() as usize, handler::<{ Op::SetNamed.code() }, false>)
    .with(Op::SetNamedSloppy.code() as usize, handler::<{ Op::SetNamedSloppy.code() }, false>)
    .with(Op::DefineNamed.code() as usize, handler::<{ Op::DefineNamed.code() }, false>)
    .with(Op::GetPrivate.code() as usize, handler::<{ Op::GetPrivate.code() }, false>)
    .with(Op::SetPrivate.code() as usize, handler::<{ Op::SetPrivate.code() }, false>)
    .with(Op::DefinePrivate.code() as usize, handler::<{ Op::DefinePrivate.code() }, false>)
    .with(Op::HasPrivate.code() as usize, handler::<{ Op::HasPrivate.code() }, false>)
    .with(Op::GetNamedSuper.code() as usize, handler::<{ Op::GetNamedSuper.code() }, false>)
    .with(Op::GetKeyed.code() as usize, handler::<{ Op::GetKeyed.code() }, false>)
    .with(Op::SetKeyed.code() as usize, handler::<{ Op::SetKeyed.code() }, false>)
    .with(Op::SetKeyedSloppy.code() as usize, handler::<{ Op::SetKeyedSloppy.code() }, false>)
    .with(Op::DefineKeyed.code() as usize, handler::<{ Op::DefineKeyed.code() }, false>)
    .with(Op::DefineInLiteral.code() as usize, handler::<{ Op::DefineInLiteral.code() }, false>)
    .with(Op::SetInArrayLiteral.code() as usize, handler::<{ Op::SetInArrayLiteral.code() }, false>)
    .with(Op::DefineInLiteralNamed.code() as usize, handler::<{ Op::DefineInLiteralNamed.code() }, false>)
    .with(Op::DefineKeyedNamed.code() as usize, handler::<{ Op::DefineKeyedNamed.code() }, false>)
    .with(Op::DeleteStrict.code() as usize, handler::<{ Op::DeleteStrict.code() }, false>)
    .with(Op::DeleteSloppy.code() as usize, handler::<{ Op::DeleteSloppy.code() }, false>)
    .with(Op::In.code() as usize, handler::<{ Op::In.code() }, false>)
    .with(Op::InstanceOf.code() as usize, handler::<{ Op::InstanceOf.code() }, false>)
    .with(Op::LoadGlobal.code() as usize, handler::<{ Op::LoadGlobal.code() }, false>)
    .with(Op::LoadGlobalTypeof.code() as usize, handler::<{ Op::LoadGlobalTypeof.code() }, false>)
    .with(Op::StoreGlobal.code() as usize, handler::<{ Op::StoreGlobal.code() }, false>)
    .with(Op::StoreGlobalSloppy.code() as usize, handler::<{ Op::StoreGlobalSloppy.code() }, false>)
    .with(Op::LoadLookup.code() as usize, handler::<{ Op::LoadLookup.code() }, false>)
    .with(Op::LoadLookupTypeof.code() as usize, handler::<{ Op::LoadLookupTypeof.code() }, false>)
    .with(Op::StoreLookupStrict.code() as usize, handler::<{ Op::StoreLookupStrict.code() }, false>)
    .with(Op::StoreLookupSloppy.code() as usize, handler::<{ Op::StoreLookupSloppy.code() }, false>)
    .with(Op::StoreLookupHoisting.code() as usize, handler::<{ Op::StoreLookupHoisting.code() }, false>)
    .with(Op::InitializeLookupThis.code() as usize, handler::<{ Op::InitializeLookupThis.code() }, false>)
    .with(Op::DeleteLookup.code() as usize, handler::<{ Op::DeleteLookup.code() }, false>)
    .with(Op::LoadModule.code() as usize, handler::<{ Op::LoadModule.code() }, false>)
    .with(Op::StoreModule.code() as usize, handler::<{ Op::StoreModule.code() }, false>)
    .with(Op::LoadContext.code() as usize, handler::<{ Op::LoadContext.code() }, false>)
    .with(Op::StoreContext.code() as usize, handler::<{ Op::StoreContext.code() }, false>)
    .with(Op::ContextUp.code() as usize, handler::<{ Op::ContextUp.code() }, false>)
    .with(Op::NewFunctionContext.code() as usize, handler::<{ Op::NewFunctionContext.code() }, false>)
    .with(Op::NewBlockContext.code() as usize, handler::<{ Op::NewBlockContext.code() }, false>)
    .with(Op::NewCatchContext.code() as usize, handler::<{ Op::NewCatchContext.code() }, false>)
    .with(Op::NewWithContext.code() as usize, handler::<{ Op::NewWithContext.code() }, false>)
    .with(Op::ContextOf.code() as usize, handler::<{ Op::ContextOf.code() }, false>)
    .with(Op::LoadNewTarget.code() as usize, handler::<{ Op::LoadNewTarget.code() }, false>)
    .with(Op::CheckHole.code() as usize, handler::<{ Op::CheckHole.code() }, false>)
    .with(Op::CheckSuperCalled.code() as usize, handler::<{ Op::CheckSuperCalled.code() }, false>)
    .with(Op::CheckSuperNotCalled.code() as usize, handler::<{ Op::CheckSuperNotCalled.code() }, false>)
    .with(Op::CheckSuperConstructor.code() as usize, handler::<{ Op::CheckSuperConstructor.code() }, false>)
    .with(Op::TypeOf.code() as usize, handler::<{ Op::TypeOf.code() }, false>)
    .with(Op::TestTypeOf.code() as usize, handler::<{ Op::TestTypeOf.code() }, false>)
    .with(Op::TestNull.code() as usize, handler::<{ Op::TestNull.code() }, false>)
    .with(Op::TestUndefined.code() as usize, handler::<{ Op::TestUndefined.code() }, false>)
    .with(Op::TestUndetectable.code() as usize, handler::<{ Op::TestUndetectable.code() }, false>)
    .with(Op::ToBoolean.code() as usize, handler::<{ Op::ToBoolean.code() }, false>)
    .with(Op::LogicalNot.code() as usize, handler::<{ Op::LogicalNot.code() }, false>)
    .with(Op::ToNumber.code() as usize, handler::<{ Op::ToNumber.code() }, false>)
    .with(Op::ToNumeric.code() as usize, handler::<{ Op::ToNumeric.code() }, false>)
    .with(Op::ToString.code() as usize, handler::<{ Op::ToString.code() }, false>)
    .with(Op::ToName.code() as usize, handler::<{ Op::ToName.code() }, false>)
    .with(Op::ToObject.code() as usize, handler::<{ Op::ToObject.code() }, false>)
    .with(Op::JumpIfTrue.code() as usize, handler::<{ Op::JumpIfTrue.code() }, false>)
    .with(Op::JumpIfFalse.code() as usize, handler::<{ Op::JumpIfFalse.code() }, false>)
    .with(Op::JumpIfUndefined.code() as usize, handler::<{ Op::JumpIfUndefined.code() }, false>)
    .with(Op::JumpIfNotUndefined.code() as usize, handler::<{ Op::JumpIfNotUndefined.code() }, false>)
    .with(Op::JumpIfNull.code() as usize, handler::<{ Op::JumpIfNull.code() }, false>)
    .with(Op::JumpIfNotNull.code() as usize, handler::<{ Op::JumpIfNotNull.code() }, false>)
    .with(Op::JumpIfNullish.code() as usize, handler::<{ Op::JumpIfNullish.code() }, false>)
    .with(Op::JumpIfNotNullish.code() as usize, handler::<{ Op::JumpIfNotNullish.code() }, false>)
    .with(Op::JumpIfReceiver.code() as usize, handler::<{ Op::JumpIfReceiver.code() }, false>)
    .with(Op::Call.code() as usize, handler::<{ Op::Call.code() }, false>)
    .with(Op::CallNamed.code() as usize, handler::<{ Op::CallNamed.code() }, false>)
    .with(Op::CallGlobal.code() as usize, handler::<{ Op::CallGlobal.code() }, false>)
    .with(Op::CallSpread.code() as usize, handler::<{ Op::CallSpread.code() }, false>)
    .with(Op::Construct.code() as usize, handler::<{ Op::Construct.code() }, false>)
    .with(Op::ConstructSpread.code() as usize, handler::<{ Op::ConstructSpread.code() }, false>)
    .with(Op::ConstructForward.code() as usize, handler::<{ Op::ConstructForward.code() }, false>)
    .with(Op::FindConstructor.code() as usize, handler::<{ Op::FindConstructor.code() }, false>)
    .with(Op::CallRuntime.code() as usize, handler::<{ Op::CallRuntime.code() }, false>)
    .with(Op::CallIntrinsic.code() as usize, handler::<{ Op::CallIntrinsic.code() }, false>)
    .with(Op::CallJsRuntime.code() as usize, handler::<{ Op::CallJsRuntime.code() }, false>)
    .with(Op::GetIterator.code() as usize, handler::<{ Op::GetIterator.code() }, false>)
    .with(Op::ForInEnumerate.code() as usize, handler::<{ Op::ForInEnumerate.code() }, false>)
    .with(Op::ForInPrepare.code() as usize, handler::<{ Op::ForInPrepare.code() }, false>)
    .with(Op::ForInNext.code() as usize, handler::<{ Op::ForInNext.code() }, false>)
    .with(Op::JumpIfForInDone.code() as usize, handler::<{ Op::JumpIfForInDone.code() }, false>)
    .with(Op::SuspendGenerator.code() as usize, handler::<{ Op::SuspendGenerator.code() }, false>)
    .with(Op::ResumeGenerator.code() as usize, handler::<{ Op::ResumeGenerator.code() }, false>)
    .with(Op::GeneratorSwitch.code() as usize, handler::<{ Op::GeneratorSwitch.code() }, false>)
    .with(Op::Throw.code() as usize, handler::<{ Op::Throw.code() }, false>)
    .with(Op::ReThrow.code() as usize, handler::<{ Op::ReThrow.code() }, false>)
    .with(Op::SwapPendingMessage.code() as usize, handler::<{ Op::SwapPendingMessage.code() }, false>);

/// The handler of instruction `w`; `record`: a tier reads the type histories.
fn handler_of(w: Insn, record: bool) -> Handler {
    let code = ((w.bits() >> 4) & 0xFFF) as usize;
    if record { RECORDING[code] } else { RAW[code] }
}
