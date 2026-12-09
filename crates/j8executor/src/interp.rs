//! The interpreter of the instruction set of Discussion #153: one arm per operation, generic tier.
//!
//! Registers are read and written through the running frame's `base`. A call's window is the caller's topmost live
//! registers; the callee's frame starts at the window, and its result goes to the register the instruction names.

use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, FeedbackKind, Fmt, Insn, Intrinsic, LiteralValue, NativeContextIndex, Op, Runtime, Tier};
use j8framework::{BinaryOp, CompareOp, ContextKind, ContextShape, Env, Error, ErrorKind, FuncId, Numbers, ObjectData, Property, Scope, ShapeId, Slot, UnaryOp, Value, ValueKind};

use crate::{ic, Args, Budget, ExecutionData, Executor, Flow, Found, Halt, Loaded, State};

/// The kinds `istype` tests, by its immediate.
const TYPE_NAMES: [&str; 8] = ["number", "string", "symbol", "boolean", "bigint", "undefined", "function", "object"];

impl Executor<'_> {
    /// Runs one instruction of the running frame; `f.insn` is its index and `f.pc` the next one.
    #[expect(clippy::too_many_lines, reason = "one arm per operation")]
    pub(crate) fn step<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, loaded: &Loaded, prepared: &ExecutionData, w: Insn, budget: &mut Budget<'_>) -> Result<Flow<'scope>, Error> {
        let Some(op) = w.op() else { return Err(a.throw(ErrorKind::Syntax, "an invalid instruction")) };
        let f = *st.f();
        let base = f.base;
        let (d, x, y) = (base + usize::from(w.d()), base + usize::from(w.a()), base + usize::from(w.b()));
        let k = usize::from(w.b());
        let jump = |st: &mut State<'scope>, off: i64| {
            let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + off;
            st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
        };
        // The type history (Discussion #153, 6a): the operand types now, the result type after the instruction.
        let history = op.spec().feedback() == FeedbackKind::TypeHistory && w.tier() != Tier::Raw;
        let mut operands = 0;
        if history {
            // `B` names `a, b, off`; the others `d, a, b`.
            let [p, q, r] = op.spec().args();
            let (first, second) = if op.spec().fmt() == Fmt::B { (p, q) } else { (q, r) };
            let reg = |arg: Arg, i: usize| if arg == Arg::Reg { ic::TypeHistory::of(st.regs[i]) } else { 0 };
            operands = reg(first, x) | reg(second, y);
            prepared.type_history(f.insn).record(operands);
        }
        let branch = |st: &mut State<'scope>, take: bool| {
            if take {
                let to = i64::try_from(f.insn).unwrap_or(i64::MAX) + i64::from(w.off());
                st.f_mut().pc = usize::try_from(to).unwrap_or(usize::MAX);
            }
        };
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
            Op::Div | Op::FDiv => st.regs[d] = Self::binary(a, BinaryOp::Div, st.regs[x], st.regs[y])?,
            Op::Mod | Op::FRem => st.regs[d] = Self::binary(a, BinaryOp::Rem, st.regs[x], st.regs[y])?,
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
                    None => a.increment(v, i8::try_from(imm).map_err(|_| a.throw(ErrorKind::Range, "an increment out of range"))?)?,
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
                    None => a.unary(UnaryOp::Neg, v)?,
                };
            }
            Op::Not => st.regs[d] = a.unary(UnaryOp::BitNot, st.regs[x])?,
            // ---- comparisons ----
            Op::Seq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::Sne => st.regs[d] = Value::Bool(!Self::compare(a, CompareOp::StrictEq, st.regs[x], st.regs[y])?),
            Op::LooseEq => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Eq, st.regs[x], st.regs[y])?),
            Op::Slt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Lt, st.regs[x], st.regs[y])?),
            Op::Sle => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Le, st.regs[x], st.regs[y])?),
            Op::Sgt => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Gt, st.regs[x], st.regs[y])?),
            Op::Sge => st.regs[d] = Value::Bool(Self::compare(a, CompareOp::Ge, st.regs[x], st.regs[y])?),
            // ---- control flow ----
            Op::Jump => jump(st, i64::from(w.off())),
            Op::JumpLong => jump(st, i64::from(w.imm32().cast_signed())),
            Op::JumpLoop => {
                let n = Self::count_loop(prepared, f.insn);
                jump(st, i64::from(w.off()));
                if self.tier.is_some() && self.tier_osr(a, st, budget, n, f.insn)? {
                    return Ok(Flow::Frame);
                }
                return Ok(self.back_edge(a, budget));
            }
            Op::LoopInc => {
                let v = Self::binary(a, BinaryOp::Add, st.regs[x], Value::Number(1.0))?;
                st.regs[x] = v;
                if Self::compare(a, CompareOp::Lt, v, st.regs[y])? {
                    let n = Self::count_loop(prepared, f.insn);
                    jump(st, i64::from(w.off()));
                    if self.tier.is_some() && self.tier_osr(a, st, budget, n, f.insn)? {
                        return Ok(Flow::Frame);
                    }
                    return Ok(self.back_edge(a, budget));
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
            Op::JumpTable => {
                if let Some(n) = st.regs[x].as_number()
                    && n.fract() == 0.0
                {
                    #[expect(clippy::cast_possible_truncation, reason = "a case index")]
                    let case = n as i64 - i64::from(w.d().cast_signed());
                    let Some(Constant::JumpTable(cases)) = loaded.func.code.constants.get(k) else { unreachable!("a jump table") };
                    if let Some(&o) = usize::try_from(case).ok().and_then(|i| cases.get(i))
                        && o != u32::MAX
                    {
                        jump(st, i64::from(o));
                    }
                }
            }
            Op::Return => {
                // The check belongs to [[Construct]], after the body: no handler of this frame catches it.
                let v = match Self::constructed(a, st, loaded, st.regs[x]) {
                    Ok(v) => v,
                    Err(e) => {
                        st.pop_frame();
                        return Err(e);
                    }
                };
                return Ok(st.returned(v));
            }
            Op::Debugger => {
                if self.debug.is_some() {
                    self.debug_break(a, st, st.level(), true);
                }
            }
            Op::Unreachable | Op::Abort => return Err(a.throw(ErrorKind::Type, "unreachable code was reached")),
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
            Op::GetTemplateObject => st.regs[d] = Self::template_object(a, loaded, f.func, w.imm32() as usize).into(),
            Op::NewMappedArguments => {
                let env = st.regs[x].as_context();
                st.regs[d] = self.arguments(a, st, env, false)?;
            }
            Op::NewUnmappedArguments => st.regs[d] = self.arguments(a, st, None, true)?,
            Op::NewRestParameter => {
                let formals = usize::from(loaded.func.code.params);
                let rest = f.args(&st.side).get(formals..).unwrap_or(&[]).to_vec();
                st.regs[d] = a.array(rest).into();
            }
            // ---- properties ----
            Op::GetNamed => {
                let obj = st.regs[x];
                let name = Self::name_at(loaded, k);
                st.regs[d] = Self::get_named(a, prepared.property_ic(f.insn), obj, name)?;
            }
            Op::SetNamed | Op::SetNamedSloppy => {
                let (obj, v) = (st.regs[x], st.regs[d]);
                let name = Self::name_at(loaded, k);
                let ic = prepared.property_ic(f.insn);
                match obj.kind() {
                    ValueKind::Object(ob) => {
                        if !ic.set(a.mc, ob, v, true) {
                            let before = ic::Before::from(ob);
                            a.put_named(obj, name, v, op == Op::SetNamed)?;
                            ic.fill_set(a.mc, ob, name, before, true);
                        }
                    }
                    _ => a.put_named(obj, name, v, op == Op::SetNamed)?,
                }
            }
            Op::DefineNamed => {
                let v = st.regs[d];
                let name = Self::name_at(loaded, k);
                if let Some(ob) = st.regs[x].as_object() {
                    let ic = prepared.property_ic(f.insn);
                    if !ic.set(a.mc, ob, v, false) {
                        let before = ic::Before::from(ob);
                        a.define(ob, name, Property::data(v))?;
                        ic.fill_set(a.mc, ob, name, before, false);
                    }
                }
            }
            Op::GetNamedSuper => {
                let name = a.string(Self::name_at(loaded, k)).into();
                st.regs[d] = a.super_get(st.regs[x], name, st.regs[d])?;
            }
            Op::GetKeyed => st.regs[d] = a.get_keyed(st.regs[x], st.regs[y])?,
            Op::SetKeyed | Op::SetKeyedSloppy => a.put_keyed(st.regs[x], st.regs[y], st.regs[d], op == Op::SetKeyed)?,
            Op::DefineKeyed | Op::DefineInLiteral | Op::SetInArrayLiteral | Op::DefineInLiteralNamed | Op::DefineKeyedNamed => {
                let (v, key) = (st.regs[d], st.regs[y]);
                if matches!(op, Op::DefineInLiteralNamed | Op::DefineKeyedNamed)
                    && let Some(fo) = v.as_object()
                {
                    a.set_function_name(fo, key, None)?;
                }
                if let Some(ob) = st.regs[x].as_object() {
                    a.define_keyed(ob, key, Property::data(v))?;
                }
            }
            Op::DeleteStrict | Op::DeleteSloppy => {
                let ok = a.delete_keyed(st.regs[x], st.regs[y])?;
                if op == Op::DeleteStrict && !ok {
                    return Err(a.throw(ErrorKind::Type, "Cannot delete a non-configurable property"));
                }
                st.regs[d] = Value::Bool(ok);
            }
            Op::In => st.regs[d] = Value::Bool(a.has_keyed(st.regs[y], st.regs[x])?),
            Op::InstanceOf => st.regs[d] = Value::Bool(a.instance_of(st.regs[x], st.regs[y])?),
            // ---- globals, lookup slots, modules ----
            Op::LoadGlobal | Op::LoadGlobalTypeof => {
                let name = Self::name_at(loaded, w.imm32() as usize);
                st.regs[d] = self.global_load(a, prepared.global_ic(f.insn), name, op == Op::LoadGlobalTypeof)?;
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
                let extension = loaded.extension.then(|| ObjectData::default().alloc(a.mc));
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
                    return Err(a.throw(ErrorKind::Reference, "Must call super constructor in derived class before accessing 'this' or returning from derived constructor"));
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
                    let what = a.describe(c);
                    return Err(a.throw(ErrorKind::Type, &alloc::format!("Super constructor {what} of anonymous class is not a constructor")));
                }
            }
            // ---- operators with JS semantics only ----
            Op::TypeOf => st.regs[d] = a.unary(UnaryOp::Typeof, st.regs[x])?,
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
                st.regs[d] = if v.is_number() { v } else { a.to_number(v)?.into() };
            }
            Op::ToNumeric => {
                let v = st.regs[x];
                st.regs[d] = if v.is_number() {
                    v
                } else {
                    match a.to_numeric(v)? {
                        j8framework::Numeric::Number(n) => n.into(),
                        j8framework::Numeric::BigInt(b) => Value::BigInt(b),
                    }
                };
            }
            Op::ToString => st.regs[d] = a.to_string(st.regs[x])?.into(),
            Op::ToName => {
                let v = st.regs[x];
                st.regs[d] = if matches!(v.kind(), ValueKind::Symbol(_)) { v } else { a.property_key(v)?.into() };
            }
            Op::ToObject => st.regs[d] = a.to_object(st.regs[x])?.into(),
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
            // ---- calls and construction ----
            Op::Call => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                Self::record_call(prepared, f.insn, callee);
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Regs { first: win + 2, count: argc }, win, d));
            }
            Op::CallNamed => {
                let (argc, win) = (usize::from(w.a()), y);
                let receiver = st.regs[win + 1];
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = Self::get_named(a, prepared.property_ic(f.insn), receiver, name)?;
                st.regs[win] = callee;
                Self::record_call(prepared, f.insn, callee);
                return Self::served(budget, self.call_from(a, st, callee, receiver, Args::Regs { first: win + 2, count: argc }, win, win));
            }
            Op::CallGlobal => {
                let (argc, win) = (usize::from(w.a()), y);
                let name = Self::name_at(loaded, usize::from(w.d()));
                let callee = self.global_load(a, prepared.global_ic(f.insn), name, false)?;
                st.regs[win] = callee;
                st.regs[win + 1] = Value::Undefined;
                Self::record_call(prepared, f.insn, callee);
                return Self::served(budget, self.call_from(a, st, callee, Value::Undefined, Args::Regs { first: win + 2, count: argc }, win, win));
            }
            Op::CallSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, this) = (st.regs[win], st.regs[win + 1]);
                let args = Self::spread_args(a, st, win + 2, argc)?;
                return Self::served(budget, self.call_from(a, st, callee, this, Args::Values(&args), win, d));
            }
            Op::Construct | Op::ConstructSpread => {
                let (argc, win) = (usize::from(w.a()), y);
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                if op == Op::Construct {
                    Self::record_call(prepared, f.insn, callee);
                }
                let args = if op == Op::ConstructSpread { Self::spread_args(a, st, win + 2, argc)? } else { st.regs[win + 2..win + 2 + argc].to_vec() };
                return Self::served(budget, self.construct_from(a, st, callee, args, new_target, win, d));
            }
            Op::ConstructForward => {
                let win = y;
                let (callee, new_target) = (st.regs[win], st.regs[win + 1]);
                let args = f.args(&st.side);
                return Self::served(budget, self.construct_from(a, st, callee, args, new_target, win, d));
            }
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
            Op::CallJsRuntime => {
                let (argc, win) = (usize::from(w.a()), y);
                let list = st.regs[win..win + argc].to_vec();
                let arg = |i: usize| list.get(i).copied().unwrap_or_default();
                return match u8::try_from(w.d()).ok().and_then(NativeContextIndex::from_u8) {
                    Some(NativeContextIndex::ReflectApply) => {
                        let args = a.list_from_array_like(arg(2))?;
                        Self::served(budget, self.call_from(a, st, arg(0), arg(1), Args::Values(&args), win, win))
                    }
                    Some(NativeContextIndex::ReflectConstruct) => {
                        let args = a.list_from_array_like(arg(1))?;
                        let new_target = if list.len() > 2 { arg(2) } else { arg(0) };
                        Self::served(budget, self.construct_from(a, st, arg(0), args, new_target, win, win))
                    }
                    _ => Err(a.throw(ErrorKind::Type, "unsupported native context function")),
                };
            }
            // ---- iteration and generators ----
            Op::GetIterator => st.regs[d] = a.iterator_object(st.regs[x])?,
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
                let key = st.regs[y + 1].as_object().and_then(|keys| keys.elements().get(i)).unwrap_or_default();
                let still = a.has_keyed(receiver, key)?;
                st.regs[d] = if still { key } else { Value::Undefined };
            }
            Op::JumpIfForInDone => {
                let (i, n) = (st.regs[x].as_number().unwrap_or(0.0), st.regs[y].as_number().unwrap_or(0.0));
                branch(st, i >= n);
            }
            Op::SuspendGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                let live = usize::from(w.b());
                let saved = st.regs[base..base + live].to_vec();
                let continuation = u32::try_from(f.pc).unwrap_or(u32::MAX);
                Self::coroutine_mut(a, co, |c| {
                    c.frame.regs = saved;
                    c.frame.context = None;
                    c.frame.continuation = continuation;
                    c.state = j8framework::CoroutineState::Suspended;
                });
                let v = st.regs[d];
                return Ok(st.returned(v));
            }
            Op::ResumeGenerator => {
                let Some(co) = st.regs[x].as_object() else { unreachable!("a generator object") };
                let (input, saved) = Self::coroutine(co, |c| (c.input, c.frame.regs.clone()));
                st.regs[base..base + saved.len()].copy_from_slice(&saved);
                st.regs[d] = input;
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
            op => return Err(a.throw(ErrorKind::Syntax, &alloc::format!("{} is not supported by the interpreter", op.spec().mnemonic()))),
        }
        if history && op.spec().fmt() != Fmt::B {
            let result = ic::TypeHistory::of(st.regs[d]);
            let overflow = operands == ic::TypeHistory::INT32 && result == ic::TypeHistory::F64;
            prepared.type_history(f.insn).record(result | if overflow { ic::TypeHistory::OVERFLOW } else { 0 });
        }
        Ok(Flow::Next)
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

    fn binary<'scope>(a: &mut Scope<'scope, '_>, op: BinaryOp, l: Value<'scope>, r: Value<'scope>) -> Result<Value<'scope>, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y).into()),
            _ => a.binary(op, l, r),
        }
    }

    fn compare<'scope>(a: &mut Scope<'scope, '_>, op: CompareOp, l: Value<'scope>, r: Value<'scope>) -> Result<bool, Error> {
        match (l.as_number(), r.as_number()) {
            (Some(x), Some(y)) => Ok(op.numbers(x, y)),
            _ => a.compare(op, l, r),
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
        match loaded.func.code.constants.get(k) {
            Some(Constant::String(s)) => a.constant_string(loaded.id.0, slot, s).into(),
            Some(Constant::Utf16(u)) => a.constant_units(loaded.id.0, slot, u).into(),
            Some(c @ (Constant::Number(_) | Constant::BigInt(_) | Constant::AsyncIteratorSymbol)) => Self::constant(a, c),
            _ => Value::Number(k as f64),
        }
    }

    fn get_named<'scope>(a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        Ok(match obj.kind() {
            ValueKind::Object(ob) => match ic.get(ob) {
                Some(v) => v,
                None => {
                    let v = a.get_named(obj, name)?;
                    ic.fill_get(a.mc, ob, name);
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
                    let v = a.get_named(obj, name)?;
                    ic.fill_primitive(a.mc, a.context.string_proto, name);
                    v
                }
            },
            _ => a.get_named(obj, name)?,
        })
    }

    fn array_literal<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, k: usize) -> Result<Value<'scope>, Error> {
        let Some(Constant::Array(b)) = loaded.func.code.constants.get(k) else { unreachable!("an array boilerplate") };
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

    fn template_object<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, func: FuncId, k: usize) -> j8framework::JsObject<'scope> {
        let key = (func.0, u32::try_from(k).unwrap_or(u32::MAX));
        if let Some(t) = a.context.templates.get().get(&key).copied() {
            return t;
        }
        let Some(Constant::Template(t)) = loaded.func.code.constants.get(k) else { unreachable!("a template description") };
        let cooked: Vec<Value<'scope>> = t.cooked.iter().map(|c| c.as_ref().map_or(Value::Undefined, |s| a.string(s).into())).collect();
        let raw: Vec<Value<'scope>> = t.raw.iter().map(|s| a.string(s).into()).collect();
        let cooked = a.array(cooked);
        let raw = a.array(raw);
        let frozen = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: false };
        cooked.borrow_mut(a.mc).define("raw", frozen(raw.into()));
        a.context.templates.update(a.mc, |m| {
            let mut m = m.clone();
            m.insert(key, cooked);
            m
        });
        cooked
    }

    /// The arguments `first…first + argc`, the last one spread.
    fn spread_args<'scope>(a: &mut Scope<'scope, '_>, st: &State<'scope>, first: usize, argc: usize) -> Result<Vec<Value<'scope>>, Error> {
        let mut args = st.regs[first..first + argc].to_vec();
        let last = args.pop().unwrap_or_default();
        args.extend(Self::spread(a, last)?);
        Ok(args)
    }
}
