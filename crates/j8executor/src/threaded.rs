use j8bytecode::{Bytecode, Constant, OperandValue};
use j8framework::{Env, Error, ErrorKind, JsEnv, Scope, Value, ValueBits, ValueKind};

use crate::{Args, Budget, ExecutionData, Executor, Flow, Frame, Insn, Loaded, Opening, Outcome, State};

#[expect(private_interfaces, reason = "crate-internal types; the module is private")]
pub struct Cx<'r, 'scope, 'x, 'b, 'p> {
    pub exe: &'r Executor<'p>,
    pub a: &'r mut Scope<'scope, 'x>,
    pub st: &'r mut State<'scope>,
    pub loaded: &'r Loaded,
    pub prepared: &'r ExecutionData,
    pub budget: &'r mut Budget<'b>,
    pub generation: u64,
    #[cfg(not(tail_calls))]
    pub exit: Option<Exit<'scope>>,
}

impl<'r> Cx<'r, '_, '_, '_, '_> {
    #[inline]
    fn set_loaded(&mut self, loaded: &'r Loaded) {
        self.loaded = loaded;
        self.prepared = loaded.prepared();
    }
}

#[expect(private_interfaces, reason = "crate-internal types; the module is private")]
pub enum Exit<'scope> {
    Frame,
    Done(Outcome<'scope>),
    Throw(Error),
}

#[cfg(tail_calls)]
pub type Step<'scope> = Exit<'scope>;

/// What a handler returns to the loop: where to go on, or that the loop ends with [`Cx::exit`]. The two are not the variants of
/// an enum: they would share memory, and the state of the loop would then go through memory at each instruction.
#[cfg(not(tail_calls))]
pub struct Step<'scope> {
    on: bool,
    pc: *const Insn,
    regs: *mut Value<'scope>,
    acc: Value<'scope>,
}

#[cfg(not(tail_calls))]
impl Step<'_> {
    const LEFT: Self = Self { on: false, pc: core::ptr::null(), regs: core::ptr::null_mut(), acc: Value::Undefined };

    /// What a function that is not a part of the loop returned. It wrote this to memory, and only this copy of it leaves the loop
    /// free to keep its state in registers.
    #[expect(clippy::inline_always, reason = "a copy of four words")]
    #[inline(always)]
    fn copied(self) -> Self {
        let Self { on, pc, regs, acc } = self;
        Self { on, pc, regs, acc }
    }
}

#[cfg(tail_calls)]
macro_rules! leave {
    ($cx:ident, $exit:expr) => {
        return $exit
    };
}

#[cfg(not(tail_calls))]
macro_rules! leave {
    ($cx:ident, $exit:expr) => {{
        $cx.exit = Some($exit);
        return Step::LEFT;
    }};
}

pub type Handler = for<'r, 'scope, 'x, 'b, 'p> fn(&mut Cx<'r, 'scope, 'x, 'b, 'p>, *const Insn, *mut Value<'scope>, Value<'scope>) -> Step<'scope>;

#[cfg(tail_calls)]
macro_rules! next {
    ($cx:ident, $pc:expr, $regs:ident, $acc:expr) => {{
        let pc: *const Insn = $pc;
        become (unsafe { (*pc).handler.get() })($cx, pc, $regs, $acc)
    }};
}

#[cfg(not(tail_calls))]
macro_rules! next {
    ($cx:ident, $pc:expr, $regs:ident, $acc:expr) => {{
        let pc: *const Insn = $pc;
        return Step { on: true, pc, regs: $regs, acc: $acc };
    }};
}

macro_rules! handlers {
    ($($name:ident($cx:ident, $pc:ident, $regs:ident, $acc:ident, $o:ident) $body:block)*) => {$(
        #[allow(unused_mut, unused_variables, clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "operands are in range")]
        #[cfg_attr(not(tail_calls), inline(always))]
        fn $name<'scope>($cx: &mut Cx<'_, 'scope, '_, '_, '_>, $pc: *const Insn, $regs: *mut Value<'scope>, mut $acc: Value<'scope>) -> Step<'scope> {
            let $o = unsafe { &*$pc }.operands();
            $body
        }
    )*};
}

macro_rules! step {
    ($pc:ident) => {
        unsafe { $pc.add(1) }
    };
}

macro_rules! target {
    ($cx:ident, $pc:ident) => {
        unsafe { $cx.prepared.insns.as_ptr().add((*$pc).link as usize) }
    };
}

macro_rules! property_cache {
    ($cx:ident, $pc:ident) => {
        &$cx.prepared.ics[unsafe { (*$pc).link } as usize]
    };
}

macro_rules! reg {
    ($cx:ident, $regs:ident, $k:expr) => {{
        let k = $k;
        if k > Loaded::SPECIAL_LIMIT { unsafe { *$regs.offset(k as isize) } } else { Executor::reg(&$cx.st.regs, $cx.st.f(), k) }
    }};
}

#[cfg(tail_calls)]
macro_rules! run {
    ($h:ident, $cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        become $h($cx, $pc, $regs, $acc)
    };
}

#[cfg(not(tail_calls))]
macro_rules! run {
    ($h:ident, $cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        return $h($cx, $pc, $regs, $acc).copied()
    };
}

#[cfg(tail_calls)]
macro_rules! fall {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        become slow($cx, $pc, $regs, $acc)
    };
}

#[cfg(not(tail_calls))]
macro_rules! fall {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        return slow($cx, $pc, $regs, $acc).copied()
    };
}

#[cfg(tail_calls)]
macro_rules! pass {
    ($f:ident, $cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        become $f($cx, $pc, $regs, $acc)
    };
}

#[cfg(not(tail_calls))]
macro_rules! pass {
    ($f:ident, $cx:ident, $pc:ident, $regs:ident, $acc:ident) => {
        return $f($cx, $pc, $regs, $acc).copied()
    };
}

macro_rules! arith {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $l:expr, $r:expr, $sym:tt) => {{
        let (l, r) = ($l, $r);
        let (Some(x), Some(y)) = (l.as_number(), r.as_number()) else { fall!($cx, $pc, $regs, $acc) };
        next!($cx, step!($pc), $regs, Value::Number(x $sym y))
    }};
}

macro_rules! relational {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $o:ident, $sym:tt) => {{
        let l = reg!($cx, $regs, $o[0]);
        let (Some(x), Some(y)) = (l.as_number(), $acc.as_number()) else { fall!($cx, $pc, $regs, $acc) };
        next!($cx, step!($pc), $regs, Value::Bool(x $sym y))
    }};
}

macro_rules! jump_if {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $when:expr) => {{
        if $when {
            next!($cx, target!($cx, $pc), $regs, $acc)
        }
        next!($cx, step!($pc), $regs, $acc)
    }};
}

#[inline]
fn nullish(v: Value<'_>) -> bool {
    v.bits() == ValueBits::UNDEFINED || v.bits() == ValueBits::NULL
}

#[inline(never)]
fn same<'scope>(l: Value<'scope>, r: Value<'scope>) -> bool {
    l == r
}

#[inline(never)]
fn loosely_same<'scope>(l: Value<'scope>, r: Value<'scope>) -> Option<bool> {
    match (l.kind(), r.kind()) {
        (ValueKind::Undefined | ValueKind::Null, _) | (_, ValueKind::Undefined | ValueKind::Null) => Some(nullish(l) && nullish(r)),
        (ValueKind::String(_), ValueKind::String(_)) | (ValueKind::Bool(_), ValueKind::Bool(_)) | (ValueKind::Symbol(_), ValueKind::Symbol(_)) | (ValueKind::Object(_), ValueKind::Object(_)) => {
            Some(l == r)
        }
        _ => None,
    }
}

#[inline]
fn outer(context: Value<'_>, depth: OperandValue) -> Option<JsEnv<'_>> {
    let mut e = context.as_context()?;
    for _ in 0..depth {
        e = e.parent?;
    }
    Some(e)
}

handlers! {
    ldar(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, reg!(cx, regs, o[0])) }
    star(cx, pc, regs, acc, o) {
        if o[0] > Loaded::SPECIAL_LIMIT {
            unsafe { *regs.offset(o[0] as isize) = acc };
            next!(cx, step!(pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    mov(cx, pc, regs, acc, o) {
        if o[1] > Loaded::SPECIAL_LIMIT {
            let v = reg!(cx, regs, o[0]);
            unsafe { *regs.offset(o[1] as isize) = v };
            next!(cx, step!(pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    lda_zero(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Number(0.0)) }
    lda_smi(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Number(o[0] as f64)) }
    lda_undefined(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Undefined) }
    lda_null(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Null) }
    lda_the_hole(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Uninit) }
    lda_true(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(true)) }
    lda_false(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(false)) }
    add(cx, pc, regs, acc, o) {
        let l = reg!(cx, regs, o[0]);
        if let (Some(x), Some(y)) = (l.as_number(), acc.as_number()) {
            next!(cx, step!(pc), regs, Value::Number(x + y))
        }
        pass!(add_text, cx, pc, regs, acc)
    }
    sub(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, -) }
    mul(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, *) }
    div(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, /) }
    add_smi(cx, pc, regs, acc, o) {
        if let Some(x) = acc.as_number() {
            next!(cx, step!(pc), regs, Value::Number(x + o[0] as f64))
        }
        pass!(add_smi_text, cx, pc, regs, acc)
    }
    sub_smi(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), -) }
    mul_smi(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), *) }
    div_smi(cx, pc, regs, acc, o) { arith!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), /) }
    inc(cx, pc, regs, acc, o) {
        if let Some(x) = acc.as_number() {
            next!(cx, step!(pc), regs, Value::Number(x + 1.0))
        }
        fall!(cx, pc, regs, acc)
    }
    dec(cx, pc, regs, acc, o) {
        if let Some(x) = acc.as_number() {
            next!(cx, step!(pc), regs, Value::Number(x - 1.0))
        }
        fall!(cx, pc, regs, acc)
    }
    test_less_than(cx, pc, regs, acc, o) { relational!(cx, pc, regs, acc, o, <) }
    test_greater_than(cx, pc, regs, acc, o) { relational!(cx, pc, regs, acc, o, >) }
    test_less_than_or_equal(cx, pc, regs, acc, o) { relational!(cx, pc, regs, acc, o, <=) }
    test_greater_than_or_equal(cx, pc, regs, acc, o) { relational!(cx, pc, regs, acc, o, >=) }
    test_equal_strict(cx, pc, regs, acc, o) {
        let l = reg!(cx, regs, o[0]);
        match (l.as_number(), acc.as_number()) {
            (Some(x), Some(y)) => next!(cx, step!(pc), regs, Value::Bool(x == y)),
            _ => next!(cx, step!(pc), regs, Value::Bool(l.bits() == acc.bits() || same(l, acc))),
        }
    }
    test_equal(cx, pc, regs, acc, o) {
        let l = reg!(cx, regs, o[0]);
        if let (Some(x), Some(y)) = (l.as_number(), acc.as_number()) {
            next!(cx, step!(pc), regs, Value::Bool(x == y))
        }
        match loosely_same(l, acc) {
            Some(r) => next!(cx, step!(pc), regs, Value::Bool(r)),
            None => fall!(cx, pc, regs, acc),
        }
    }
    test_reference_equal(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(reg!(cx, regs, o[0]).bits() == acc.bits())) }
    test_undetectable(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(nullish(acc))) }
    test_null(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(acc.bits() == ValueBits::NULL)) }
    test_undefined(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(acc.bits() == ValueBits::UNDEFINED)) }
    logical_not(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(!cx.a.to_boolean(acc))) }
    to_boolean(cx, pc, regs, acc, o) { next!(cx, step!(pc), regs, Value::Bool(cx.a.to_boolean(acc))) }
    negate(cx, pc, regs, acc, o) {
        let Some(x) = acc.as_number() else { fall!(cx, pc, regs, acc) };
        next!(cx, step!(pc), regs, Value::Number(-x))
    }
    bitwise_not(cx, pc, regs, acc, o) {
        let Some(x) = int32(acc) else { fall!(cx, pc, regs, acc) };
        next!(cx, step!(pc), regs, Value::Number(f64::from(!x)))
    }
    to_number(cx, pc, regs, acc, o) {
        if acc.is_number() {
            next!(cx, step!(pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    jump(cx, pc, regs, acc, o) { next!(cx, target!(cx, pc), regs, acc) }
    jump_if_true(cx, pc, regs, acc, o) {
        if acc.bits() == ValueBits::TRUE {
            next!(cx, target!(cx, pc), regs, acc)
        }
        next!(cx, step!(pc), regs, acc)
    }
    jump_if_false(cx, pc, regs, acc, o) {
        if acc.bits() == ValueBits::FALSE {
            next!(cx, target!(cx, pc), regs, acc)
        }
        next!(cx, step!(pc), regs, acc)
    }
    jump_if_to_boolean_true(cx, pc, regs, acc, o) {
        if cx.a.to_boolean(acc) {
            next!(cx, target!(cx, pc), regs, acc)
        }
        next!(cx, step!(pc), regs, acc)
    }
    jump_if_to_boolean_false(cx, pc, regs, acc, o) {
        if cx.a.to_boolean(acc) {
            next!(cx, step!(pc), regs, acc)
        }
        next!(cx, target!(cx, pc), regs, acc)
    }
    jump_if_null(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, acc.bits() == ValueBits::NULL) }
    jump_if_not_null(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, acc.bits() != ValueBits::NULL) }
    jump_if_undefined(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, acc.bits() == ValueBits::UNDEFINED) }
    jump_if_not_undefined(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, acc.bits() != ValueBits::UNDEFINED) }
    jump_if_undefined_or_null(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, nullish(acc)) }
    jump_if_js_receiver(cx, pc, regs, acc, o) { jump_if!(cx, pc, regs, acc, acc.as_object().is_some()) }
    switch_on_smi(cx, pc, regs, acc, o) {
        if let Some(x) = int32(acc) {
            let i = OperandValue::from(x) - o[2];
            let first = unsafe { (*pc).link } as usize;
            if (0..o[1]).contains(&i)
                && let Some(&to) = cx.prepared.tables.get(first + i as usize)
                && to != u32::MAX
            {
                next!(cx, unsafe { cx.prepared.insns.as_ptr().add(to as usize) }, regs, acc)
            }
        }
        next!(cx, step!(pc), regs, acc)
    }
    jump_loop(cx, pc, regs, acc, o) {
        if cx.budget.tick > 0 {
            cx.budget.tick -= 1;
            next!(cx, target!(cx, pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    lda_current_context_slot(cx, pc, regs, acc, o) {
        match unsafe { *regs.sub(Frame::CONTEXT) }.as_context() {
            Some(e) => next!(cx, step!(pc), regs, e.load(Executor::env_index(o[0]))),
            None => fall!(cx, pc, regs, acc),
        }
    }
    lda_context_slot(cx, pc, regs, acc, o) {
        match outer(reg!(cx, regs, o[0]), o[2]) {
            Some(e) => next!(cx, step!(pc), regs, e.load(Executor::env_index(o[1]))),
            None => fall!(cx, pc, regs, acc),
        }
    }
    sta_context_slot(cx, pc, regs, acc, o) {
        match outer(reg!(cx, regs, o[0]), o[2]) {
            Some(e) => {
                Env::set(e, cx.a.mc, Executor::env_index(o[1]), acc);
                next!(cx, step!(pc), regs, acc)
            }
            None => fall!(cx, pc, regs, acc),
        }
    }
    sta_current_context_slot(cx, pc, regs, acc, o) {
        match unsafe { *regs.sub(Frame::CONTEXT) }.as_context() {
            Some(e) => {
                Env::set(e, cx.a.mc, Executor::env_index(o[0]), acc);
                next!(cx, step!(pc), regs, acc)
            }
            None => fall!(cx, pc, regs, acc),
        }
    }
    throw_reference_error_if_hole(cx, pc, regs, acc, o) {
        if acc.bits() == ValueBits::UNINIT {
            fall!(cx, pc, regs, acc)
        }
        next!(cx, step!(pc), regs, acc)
    }
    push_context(cx, pc, regs, acc, o) {
        if o[0] > Loaded::SPECIAL_LIMIT && acc.as_context().is_some() {
            unsafe {
                *regs.offset(o[0] as isize) = *regs.sub(Frame::CONTEXT);
                *regs.sub(Frame::CONTEXT) = acc;
            }
            next!(cx, step!(pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    pop_context(cx, pc, regs, acc, o) {
        let e = reg!(cx, regs, o[0]);
        unsafe { *regs.sub(Frame::CONTEXT) = if e.as_context().is_some() { e } else { Value::Undefined } };
        next!(cx, step!(pc), regs, acc)
    }
    create_block_context(cx, pc, regs, acc, o) {
        let parent = unsafe { *regs.sub(Frame::CONTEXT) }.as_context();
        next!(cx, step!(pc), regs, cx.loaded.block_context(cx.a, o[0], parent))
    }
    create_closure(cx, pc, regs, acc, o) {
        let env = unsafe { *regs.sub(Frame::CONTEXT) }.as_context();
        next!(cx, step!(pc), regs, cx.exe.create_closure(cx.a, cx.loaded, o[0], env).into())
    }
    get_named_property(cx, pc, regs, acc, o) {
        if let Some(ob) = reg!(cx, regs, o[0]).as_object() {
            let ic = property_cache!(cx, pc);
            if let Some(v) = ic.get(ob) {
                next!(cx, step!(pc), regs, v)
            }
        }
        pass!(get_named_more, cx, pc, regs, acc)
    }
    lda_constant(cx, pc, regs, acc, o) {
        let k = o[0] as usize;
        let slot = o[0] as u32;
        match &cx.loaded.func.bytecode.constants[k] {
            Constant::String(s) => {
                let v = cx.a.constant_string(cx.loaded.id.0, slot, s);
                next!(cx, step!(pc), regs, Value::String(v))
            }
            Constant::Utf16(u) => {
                let v = cx.a.constant_units(cx.loaded.id.0, slot, u);
                next!(cx, step!(pc), regs, Value::String(v))
            }
            _ => fall!(cx, pc, regs, acc),
        }
    }
    lda_global(cx, pc, regs, acc, o) {
        let (scope, global) = (cx.a.context.script_scope, cx.a.context.global);
        let ic = cx.prepared.global_ic(o[1] as usize).expect("a global feedback slot");
        match ic.get(scope, global) {
            Some(v) => next!(cx, step!(pc), regs, v),
            None => fall!(cx, pc, regs, acc),
        }
    }
}

#[inline(never)]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a register index fits in isize and a feedback slot is not negative")]
fn get_named_more<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    let ic = property_cache!(cx, pc);
    if let Some(ob) = reg!(cx, regs, o[0]).as_object() {
        if ic.names_length()
            && let Some(n) = ob.array_length()
        {
            next!(cx, step!(pc), regs, Value::Number(f64::from(n)))
        }
        if let Some(v) = ic.get_more(ob) {
            next!(cx, step!(pc), regs, v)
        }
        fall!(cx, pc, regs, acc)
    }
    if let Some(s) = reg!(cx, regs, o[0]).as_string() {
        if ic.names_length() {
            let n = u32::try_from(s.utf16_len()).unwrap_or(u32::MAX);
            next!(cx, step!(pc), regs, Value::Number(f64::from(n)))
        }
        if let Some(v) = ic.string_value(cx.a.context.string_proto) {
            next!(cx, step!(pc), regs, v)
        }
    }
    fall!(cx, pc, regs, acc)
}

#[inline(never)]
#[allow(clippy::cast_possible_truncation, reason = "a register index fits in isize")]
fn set_named_more<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    if let Some(ob) = reg!(cx, regs, o[0]).as_object()
        && property_cache!(cx, pc).set_more(cx.a.mc, ob, acc, true)
    {
        next!(cx, step!(pc), regs, acc)
    }
    fall!(cx, pc, regs, acc)
}

#[inline(never)]
#[allow(clippy::cast_possible_truncation, reason = "a register index fits in isize")]
fn get_keyed_number<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    if let (Some(ob), Some(i)) = (reg!(cx, regs, o[0]).as_object(), Executor::index(acc))
        && let Some(x) = Scope::typed_number(ob, i)
    {
        next!(cx, step!(pc), regs, Value::Number(x))
    }
    if let Some(i) = acc.as_number()
        && let Some(v) = cx.a.element_at(reg!(cx, regs, o[0]), i)
    {
        next!(cx, step!(pc), regs, v)
    }
    fall!(cx, pc, regs, acc)
}

#[inline(never)]
#[allow(clippy::cast_possible_truncation, reason = "a register index fits in isize")]
fn set_keyed_number<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    if let (Some(ob), Some(i), Some(x)) = (reg!(cx, regs, o[0]).as_object(), Executor::index(reg!(cx, regs, o[1])), acc.as_number())
        && cx.a.set_typed_number(ob, i, x)
    {
        next!(cx, step!(pc), regs, acc)
    }
    fall!(cx, pc, regs, acc)
}

#[inline(never)]
#[allow(clippy::cast_possible_truncation, reason = "a register index fits in isize")]
fn add_text<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    if let Some(v) = cx.a.try_concat(reg!(cx, regs, o[0]), acc) {
        next!(cx, step!(pc), regs, v)
    }
    fall!(cx, pc, regs, acc)
}

#[inline(never)]
#[allow(clippy::cast_precision_loss, reason = "an smi operand fits in an f64")]
fn add_smi_text<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let o = unsafe { &*pc }.operands();
    if let Some(v) = cx.a.try_concat(acc, Value::Number(o[0] as f64)) {
        next!(cx, step!(pc), regs, v)
    }
    fall!(cx, pc, regs, acc)
}

pub enum Entered<'scope> {
    At(*const Insn, *mut Value<'scope>, Value<'scope>),
    Throw(Error),
    No,
}

#[inline]
fn enter<'r, 'scope>(cx: &mut Cx<'r, 'scope, '_, '_, '_>, pc: *const Insn, callee: Value<'scope>, this: Value<'scope>, args: Args<'_, 'scope>, fb: OperandValue) -> Entered<'scope> {
    let Some(o) = callee.as_object() else { return Entered::No };
    let Some(c) = o.closure() else { return Entered::No };
    let l: &'r Loaded = cx.exe.code(&c);
    if l.class_constructor || !cx.st.room() {
        return Entered::No;
    }
    Executor::record_call(cx.prepared, fb, c.func);
    let at = usize::try_from(unsafe { pc.offset_from(cx.prepared.insns.as_ptr()) }).unwrap_or(0);
    let f = cx.st.f_mut();
    f.insn = at;
    f.pc = at + 1;
    if l.tier.get() != 0
        && let Some(t) = &cx.exe.tier
        && let Args::Values(vals) = args
    {
        let r = cx.exe.deep(cx.st.level() + 1, || {
            let _raw = cx.exe.raw_frame(cx.a.stop);
            t.call(cx.exe, cx.a, c.func, callee, this, vals)
        });
        if let Some(r) = r {
            return match r {
                Ok(v) => {
                    let base = cx.st.f().base;
                    Entered::At(unsafe { pc.add(1) }, cx.st.regs.as_mut_ptr().wrapping_add(base), v)
                }
                Err(e) => Entered::Throw(e),
            };
        }
    }
    let next = Executor::open(cx.a, &mut cx.st.regs, l, c, callee, this, args, Opening::Call);
    let base = cx.st.push(next);
    cx.set_loaded(l);
    if cx.exe.tier.is_some() {
        return tier_enter(cx);
    }
    Entered::At(cx.prepared.insns.as_ptr(), cx.st.regs.as_mut_ptr().wrapping_add(base), Value::Undefined)
}

#[inline(never)]
fn tier_enter<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>) -> Entered<'scope> {
    let l = cx.loaded;
    let n = l.calls.get().wrapping_add(1);
    l.calls.set(n);
    if l.tier.get() == 0 && !n.is_multiple_of(crate::TIER_CALLS) && !cx.exe.tier.as_ref().is_some_and(|t| t.eager()) {
        let base = cx.st.f().base;
        return Entered::At(cx.prepared.insns.as_ptr(), cx.st.regs.as_mut_ptr().wrapping_add(base), Value::Undefined);
    }
    let Some(t) = &cx.exe.tier else { unreachable!("checked by the caller") };
    let raw = cx.exe.raw_frame(cx.a.stop);
    let r = t.enter(&mut crate::Entry { exe: cx.exe, a: cx.a, st: cx.st, budget: cx.budget });
    drop(raw);
    match r {
        crate::Tiered::Threw(e) => Entered::Throw(e),
        _ => {
            let f = *cx.st.f();
            let l: &Loaded = unsafe { f.loaded.get() };
            cx.set_loaded(l);
            Entered::At(cx.prepared.insns.as_ptr().wrapping_add(f.pc), cx.st.regs.as_mut_ptr().wrapping_add(f.base), cx.st.acc)
        }
    }
}

#[inline]
fn native<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>], fb: OperandValue) -> Option<Result<Value<'scope>, Error>> {
    let o = callee.as_object()?;
    let n = o.native()?;
    Executor::record_native(cx.prepared, fb, n.f);
    if n.forward != j8framework::Forward::No || !cx.st.room() {
        return None;
    }
    sync(cx, pc);
    let r = cx.exe.native_at(cx.a, cx.st.level() + 1, Value::Undefined, |a| (n.f)(a, this, args));
    if cx.a.stops_soon() {
        cx.budget.expire();
    }
    Some(r)
}

#[inline]
fn sync(cx: &mut Cx<'_, '_, '_, '_, '_>, pc: *const Insn) {
    let at = usize::try_from(unsafe { pc.offset_from(cx.prepared.insns.as_ptr()) }).unwrap_or(0);
    let f = cx.st.f_mut();
    f.insn = at;
    f.pc = at + 1;
}

#[inline]
fn int_rem(x: f64, y: f64) -> Option<f64> {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    if !(x.abs() < EXACT && y.abs() < EXACT) {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, reason = "below 2^53, checked by converting back")]
    let (a, b) = (x as i64, y as i64);
    #[expect(clippy::cast_precision_loss, reason = "below 2^53")]
    if a as f64 != x || b as f64 != y || b == 0 {
        return None;
    }
    let r = a % b;
    #[expect(clippy::cast_precision_loss, reason = "below 2^53")]
    Some(if r == 0 && x.is_sign_negative() { -0.0 } else { r as f64 })
}

#[inline]
fn int32(v: Value<'_>) -> Option<i32> {
    let x = v.as_number()?;
    #[expect(clippy::cast_possible_truncation, reason = "checked by converting back")]
    let i = x as i32;
    (f64::from(i) == x).then_some(i)
}

macro_rules! bitwise {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $l:expr, $r:expr, |$x:ident, $y:ident| $e:expr) => {{
        let (Some($x), Some($y)) = (int32($l), int32($r)) else { fall!($cx, $pc, $regs, $acc) };
        next!($cx, step!($pc), $regs, Value::Number(f64::from($e)))
    }};
}

macro_rules! call {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $o:ident, $fb:literal, $this:expr, [$($arg:expr),*]) => {{
        let callee = reg!($cx, $regs, $o[0]);
        let args = [$($arg),*];
        match enter($cx, $pc, callee, $this, Args::Values(&args), $o[$fb]) {
            Entered::At(pc, regs, acc) => next!($cx, pc, regs, acc),
            Entered::Throw(e) => leave!($cx, Exit::Throw(e)),
            Entered::No => match native($cx, $pc, callee, $this, &args, $o[$fb]) {
                Some(Ok(v)) if $cx.a.mc.generation() != $cx.generation => {
                    $cx.st.acc = v;
                    leave!($cx, Exit::Frame);
                }
                Some(Ok(v)) => {
                    let $regs = $cx.st.regs.as_mut_ptr().wrapping_add($cx.st.f().base);
                    next!($cx, $pc.wrapping_add(1), $regs, v)
                }
                Some(Err(e)) => leave!($cx, Exit::Throw(e)),
                None => fall!($cx, $pc, $regs, $acc),
            },
        }
    }};
}

macro_rules! call_list {
    ($cx:ident, $pc:ident, $regs:ident, $acc:ident, $o:ident, $this:expr, $first:expr, $count:expr) => {{
        let callee = reg!($cx, $regs, $o[0]);
        let (first, count) = ($first, $count);
        match enter($cx, $pc, callee, $this, Args::Regs { first, count }, $o[3]) {
            Entered::At(pc, regs, acc) => next!($cx, pc, regs, acc),
            Entered::Throw(e) => leave!($cx, Exit::Throw(e)),
            Entered::No => {
                let mut list = [Value::Undefined; FEW];
                let (Some(list), Some(from)) = (list.get_mut(..count), $cx.st.regs.get(first..first + count)) else { fall!($cx, $pc, $regs, $acc) };
                list.copy_from_slice(from);
                match native($cx, $pc, callee, $this, list, $o[3]) {
                    Some(Ok(v)) if $cx.a.mc.generation() != $cx.generation => {
                        $cx.st.acc = v;
                        leave!($cx, Exit::Frame);
                    }
                    Some(Ok(v)) => {
                        let $regs = $cx.st.regs.as_mut_ptr().wrapping_add($cx.st.f().base);
                        next!($cx, $pc.wrapping_add(1), $regs, v)
                    }
                    Some(Err(e)) => leave!($cx, Exit::Throw(e)),
                    None => fall!($cx, $pc, $regs, $acc),
                }
            }
        }
    }};
}

const FEW: usize = 6;

handlers! {
    call_undefined_receiver(cx, pc, regs, acc, o) {
        let Some(first) = Executor::slot_of(cx.st.f(), o[1]) else { fall!(cx, pc, regs, acc) };
        call_list!(cx, pc, regs, acc, o, Value::Undefined, first, o[2] as usize)
    }
    call_property(cx, pc, regs, acc, o) {
        let Some(first) = Executor::slot_of(cx.st.f(), o[1]) else { fall!(cx, pc, regs, acc) };
        if o[2] < 1 {
            fall!(cx, pc, regs, acc)
        }
        let this = cx.st.regs[first];
        call_list!(cx, pc, regs, acc, o, this, first + 1, o[2] as usize - 1)
    }
    call_undefined_receiver0(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 1, Value::Undefined, []) }
    call_undefined_receiver1(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 2, Value::Undefined, [reg!(cx, regs, o[1])]) }
    call_undefined_receiver2(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 3, Value::Undefined, [reg!(cx, regs, o[1]), reg!(cx, regs, o[2])]) }
    call_property0(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 2, reg!(cx, regs, o[1]), []) }
    call_property1(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 3, reg!(cx, regs, o[1]), [reg!(cx, regs, o[2])]) }
    call_property2(cx, pc, regs, acc, o) { call!(cx, pc, regs, acc, o, 4, reg!(cx, regs, o[1]), [reg!(cx, regs, o[2]), reg!(cx, regs, o[3])]) }
    construct(cx, pc, regs, acc, o) {
        let callee = reg!(cx, regs, o[0]);
        let Some(ob) = callee.as_object() else { fall!(cx, pc, regs, acc) };
        let Some(c) = ob.closure() else { fall!(cx, pc, regs, acc) };
        let l = cx.exe.code(&c);
        if !(l.constructs || l.class_constructor) || l.generator || l.asynchronous || !cx.st.room() {
            fall!(cx, pc, regs, acc)
        }
        Executor::record_call(cx.prepared, o[3], c.func);
        sync(cx, pc);
        let this = if l.derived {
            Value::Uninit
        } else {
            match Executor::create_this(cx.a, l, acc) {
                Ok(t) => Value::Object(t),
                Err(e) => leave!(cx, Exit::Throw(e)),
            }
        };
        let first = Executor::slot_of(cx.st.f(), o[1]).unwrap_or(cx.st.regs.len());
        let args = Args::Regs { first, count: o[2] as usize };
        let next = Executor::open(cx.a, &mut cx.st.regs, l, c, callee, this, args, Opening::Construct(acc));
        let base = cx.st.push(next);
        cx.set_loaded(l);
        if cx.exe.tier.is_some() {
            match tier_enter(cx) {
                Entered::At(pc, regs, acc) => next!(cx, pc, regs, acc),
                Entered::Throw(e) => leave!(cx, Exit::Throw(e)),
                Entered::No => unreachable!("the tier runs or interprets"),
            }
        }
        let regs = cx.st.regs.as_mut_ptr().wrapping_add(base);
        next!(cx, cx.prepared.insns.as_ptr(), regs, Value::Undefined)
    }
    create_object_literal(cx, pc, regs, acc, o) {
        let ob = Executor::object_literal(cx.a, cx.loaded, o[0]);
        next!(cx, step!(pc), regs, ob.into())
    }
    set_named_property(cx, pc, regs, acc, o) {
        if let Some(ob) = reg!(cx, regs, o[0]).as_object()
            && property_cache!(cx, pc).set(cx.a.mc, ob, acc, true)
        {
            next!(cx, step!(pc), regs, acc)
        }
        pass!(set_named_more, cx, pc, regs, acc)
    }
    define_named_own_property(cx, pc, regs, acc, o) {
        if let Some(ob) = reg!(cx, regs, o[0]).as_object()
            && property_cache!(cx, pc).set(cx.a.mc, ob, acc, false)
        {
            next!(cx, step!(pc), regs, acc)
        }
        fall!(cx, pc, regs, acc)
    }
    get_keyed_property(cx, pc, regs, acc, o) {
        if let (Some(ob), Some(i)) = (reg!(cx, regs, o[0]).as_object(), Executor::index(acc))
            && ob.is_array()
            && let Some(v) = ob.elements().get(i)
        {
            next!(cx, step!(pc), regs, v)
        }
        pass!(get_keyed_number, cx, pc, regs, acc)
    }
    set_keyed_property(cx, pc, regs, acc, o) {
        if let (Some(ob), Some(i)) = (reg!(cx, regs, o[0]).as_object(), Executor::index(reg!(cx, regs, o[1])))
            && ob.write_index(cx.a.mc, u32::try_from(i).unwrap_or(u32::MAX), acc)
        {
            next!(cx, step!(pc), regs, acc)
        }
        pass!(set_keyed_number, cx, pc, regs, acc)
    }
    mod_(cx, pc, regs, acc, o) {
        let (Some(x), Some(y)) = (reg!(cx, regs, o[0]).as_number(), acc.as_number()) else { fall!(cx, pc, regs, acc) };
        match int_rem(x, y) {
            Some(r) => next!(cx, step!(pc), regs, Value::Number(r)),
            None => fall!(cx, pc, regs, acc),
        }
    }
    mod_smi(cx, pc, regs, acc, o) {
        let Some(x) = acc.as_number() else { fall!(cx, pc, regs, acc) };
        match int_rem(x, o[0] as f64) {
            Some(r) => next!(cx, step!(pc), regs, Value::Number(r)),
            None => fall!(cx, pc, regs, acc),
        }
    }
    bitwise_and(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| x & y) }
    bitwise_or(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| x | y) }
    bitwise_xor(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| x ^ y) }
    shift_left(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| x.wrapping_shl(y as u32 & 31)) }
    shift_right(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| x >> (y as u32 & 31)) }
    shift_right_logical(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, reg!(cx, regs, o[0]), acc, |x, y| (x as u32) >> (y as u32 & 31)) }
    bitwise_and_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| x & y) }
    bitwise_or_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| x | y) }
    bitwise_xor_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| x ^ y) }
    shift_left_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| x.wrapping_shl(y as u32 & 31)) }
    shift_right_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| x >> (y as u32 & 31)) }
    shift_right_logical_smi(cx, pc, regs, acc, o) { bitwise!(cx, pc, regs, acc, acc, Value::Number(o[0] as f64), |x, y| (x as u32) >> (y as u32 & 31)) }
    return_(cx, pc, regs, acc, o) {
        let acc = if unsafe { *regs.sub(Frame::NEW_TARGET) } == Value::Undefined {
            acc
        } else {
            let Some(ob) = acc.as_object().or_else(|| unsafe { *regs.sub(Frame::NEW_THIS) }.as_object()) else { fall!(cx, pc, regs, acc) };
            cx.loaded.note_instance(ob);
            ob.into()
        };
        let st = &mut *cx.st;
        if !st.pop_frame() {
            leave!(cx, Exit::Done(Outcome::Return(acc)));
        }
        let caller = st.f();
        let (at, base) = (caller.pc, caller.base);
        let l = unsafe { caller.loaded.get() };
        cx.set_loaded(l);
        let pc = unsafe { cx.prepared.insns.as_ptr().add(at) };
        let regs = cx.st.regs.as_mut_ptr().wrapping_add(base);
        next!(cx, pc, regs, acc)
    }
}

#[inline(never)]
fn slow<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, _: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let base = cx.prepared.insns.as_ptr();
    let at = usize::try_from(unsafe { pc.offset_from(base) }).unwrap_or(0);
    let st = &mut *cx.st;
    let f = st.f_mut();
    f.insn = at;
    f.pc = at + 1;
    st.acc = acc;
    let d = unsafe { &*pc };
    let r = cx.exe.step(cx.a, st, cx.loaded, cx.prepared, d, cx.budget);
    if cx.a.stops_soon() {
        cx.budget.expire();
    }
    match r {
        Ok(Flow::Next) if cx.a.mc.generation() != cx.generation => leave!(cx, Exit::Frame),
        Ok(Flow::Next) => {
            let regs = st.regs.as_mut_ptr().wrapping_add(st.f().base);
            let acc = st.acc;
            next!(cx, unsafe { base.add(cx.st.f().pc) }, regs, acc)
        }
        Ok(Flow::Frame) => leave!(cx, Exit::Frame),
        Ok(Flow::Done(o)) => leave!(cx, Exit::Done(o)),
        Err(e) => leave!(cx, Exit::Throw(e)),
    }
}

fn hold<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, acc: Value<'scope>) -> usize {
    let at = usize::try_from(unsafe { pc.offset_from(cx.prepared.insns.as_ptr()) }).unwrap_or(0);
    let f = cx.st.f_mut();
    f.insn = at;
    f.pc = at;
    cx.st.acc = acc;
    cx.st.level()
}

pub fn brk<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, _: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let level = hold(cx, pc, acc);
    cx.exe.debug_break(cx.a, cx.st, level, false);
    let regs = cx.st.regs.as_mut_ptr().wrapping_add(cx.st.f().base);
    let acc = cx.st.acc;
    let h = Insn::handler(unsafe { (*pc).bytecode });
    run!(h, cx, pc, regs, acc)
}

fn statement<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, _: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
    let level = hold(cx, pc, acc);
    cx.exe.debug_break(cx.a, cx.st, level, true);
    let regs = cx.st.regs.as_mut_ptr().wrapping_add(cx.st.f().base);
    let acc = cx.st.acc;
    next!(cx, step!(pc), regs, acc)
}

fn illegal<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, _: *const Insn, _: *mut Value<'scope>, _: Value<'scope>) -> Step<'scope> {
    leave!(cx, Exit::Throw(cx.a.throw(ErrorKind::Syntax, "ran past the end of the bytecode")))
}

macro_rules! ops {
    ($($first:ident $(| $rest:ident)* => $h:ident,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum Op {
            $($first,)*
            Illegal,
            Statement,
            Break,
            Slow,
        }

        impl Insn {
            pub fn handler(bytecode: Bytecode) -> Handler {
                use Bytecode as B;
                match bytecode {
                    $(B::$first $(| B::$rest)* => $h,)*
                    B::Illegal => illegal,
                    B::Debugger => statement,
                    _ => slow,
                }
            }

            pub fn op(bytecode: Bytecode) -> Op {
                use Bytecode as B;
                match bytecode {
                    $(B::$first $(| B::$rest)* => Op::$first,)*
                    B::Illegal => Op::Illegal,
                    B::Debugger => Op::Statement,
                    _ => Op::Slow,
                }
            }
        }

        #[cfg(not(tail_calls))]
        #[inline(always)]
        fn dispatch<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>, pc: *const Insn, regs: *mut Value<'scope>, acc: Value<'scope>) -> Step<'scope> {
            match unsafe { (*pc).op.get() } {
                $(Op::$first => $h(cx, pc, regs, acc),)*
                Op::Illegal => illegal(cx, pc, regs, acc).copied(),
                Op::Statement => statement(cx, pc, regs, acc).copied(),
                Op::Break => brk(cx, pc, regs, acc).copied(),
                Op::Slow => slow(cx, pc, regs, acc).copied(),
            }
        }
    };
}

ops! {
    Ldar => ldar,
    Star => star,
    Mov => mov,
    LdaZero => lda_zero,
    LdaSmi => lda_smi,
    LdaUndefined => lda_undefined,
    LdaNull => lda_null,
    LdaTheHole => lda_the_hole,
    LdaTrue => lda_true,
    LdaFalse => lda_false,
    LdaConstant => lda_constant,
    Add => add,
    Sub => sub,
    Mul => mul,
    Div => div,
    AddSmi => add_smi,
    SubSmi => sub_smi,
    MulSmi => mul_smi,
    DivSmi => div_smi,
    Inc => inc,
    Dec => dec,
    TestLessThan => test_less_than,
    TestGreaterThan => test_greater_than,
    TestLessThanOrEqual => test_less_than_or_equal,
    TestGreaterThanOrEqual => test_greater_than_or_equal,
    TestEqualStrict => test_equal_strict,
    TestEqual => test_equal,
    TestReferenceEqual => test_reference_equal,
    TestUndetectable => test_undetectable,
    TestNull => test_null,
    TestUndefined => test_undefined,
    LogicalNot | ToBooleanLogicalNot => logical_not,
    ToBoolean => to_boolean,
    Negate => negate,
    BitwiseNot => bitwise_not,
    ToNumber | ToNumeric => to_number,
    JumpIfNull | JumpIfNullConstant => jump_if_null,
    JumpIfNotNull | JumpIfNotNullConstant => jump_if_not_null,
    JumpIfUndefined | JumpIfUndefinedConstant => jump_if_undefined,
    JumpIfNotUndefined | JumpIfNotUndefinedConstant => jump_if_not_undefined,
    JumpIfUndefinedOrNull | JumpIfUndefinedOrNullConstant => jump_if_undefined_or_null,
    JumpIfJSReceiver | JumpIfJSReceiverConstant => jump_if_js_receiver,
    LdaContextSlot | LdaContextSlotNoCell | LdaImmutableContextSlot => lda_context_slot,
    StaContextSlot | StaContextSlotNoCell => sta_context_slot,
    Jump | JumpConstant => jump,
    JumpIfTrue | JumpIfTrueConstant => jump_if_true,
    JumpIfFalse | JumpIfFalseConstant => jump_if_false,
    JumpIfToBooleanTrue | JumpIfToBooleanTrueConstant => jump_if_to_boolean_true,
    JumpIfToBooleanFalse | JumpIfToBooleanFalseConstant => jump_if_to_boolean_false,
    JumpLoop => jump_loop,
    SwitchOnSmiNoFeedback => switch_on_smi,
    LdaCurrentContextSlot | LdaCurrentContextSlotNoCell | LdaImmutableCurrentContextSlot => lda_current_context_slot,
    StaCurrentContextSlot | StaCurrentContextSlotNoCell => sta_current_context_slot,
    ThrowReferenceErrorIfHole => throw_reference_error_if_hole,
    PushContext => push_context,
    PopContext => pop_context,
    CreateBlockContext => create_block_context,
    CreateClosure => create_closure,
    GetNamedProperty => get_named_property,
    LdaGlobal => lda_global,
    CallUndefinedReceiver0 => call_undefined_receiver0,
    CallUndefinedReceiver1 => call_undefined_receiver1,
    CallUndefinedReceiver2 => call_undefined_receiver2,
    CallUndefinedReceiver => call_undefined_receiver,
    CallProperty | CallAnyReceiver => call_property,
    CallProperty0 => call_property0,
    CallProperty1 => call_property1,
    CallProperty2 => call_property2,
    Return => return_,
    Construct => construct,
    CreateObjectLiteral => create_object_literal,
    SetNamedProperty => set_named_property,
    DefineNamedOwnProperty => define_named_own_property,
    GetKeyedProperty => get_keyed_property,
    SetKeyedProperty => set_keyed_property,
    Mod => mod_,
    ModSmi => mod_smi,
    BitwiseAnd => bitwise_and,
    BitwiseOr => bitwise_or,
    BitwiseXor => bitwise_xor,
    ShiftLeft => shift_left,
    ShiftRight => shift_right,
    ShiftRightLogical => shift_right_logical,
    BitwiseAndSmi => bitwise_and_smi,
    BitwiseOrSmi => bitwise_or_smi,
    BitwiseXorSmi => bitwise_xor_smi,
    ShiftLeftSmi => shift_left_smi,
    ShiftRightSmi => shift_right_smi,
    ShiftRightLogicalSmi => shift_right_logical_smi,
}

// Executor::threaded is the interpreter's dispatch loop. Its speed depends on where it sits within a memory page:
// two builds with byte-identical machine code for it, 384 bytes apart within a 16 KB page, ran the same tight loop 8 %
// apart in cycles with the same number of instructions. Any unrelated change elsewhere in a binary moves it, so it is
// pinned to the start of a page, the same place in every build:
// - #[link_section] puts threaded in a section of its own (on Linux a name outside .text.*, so that the linker keeps
//   it as an output section of its own instead of merging it into .text);
// - global_asm! puts an anchor in the same section: PIN bytes of padding aligned to PIN. The linker aligns a section
//   to the largest alignment of its pieces, so the section starts on a PIN boundary; whichever of the two the linker
//   places first, threaded starts on a PIN boundary (right at the start, or right after the anchor's PIN bytes).
//   Nothing refers to the anchor, so it is marked to be kept: .no_dead_strip (Mach-O), the R flag (ELF
//   SHF_GNU_RETAIN, against --gc-sections).
// PIN is 16 KB (Apple silicon's page; Linux keeps the alignment at load time, as the load segment's p_align follows
// its sections). macOS on x86_64 aligns sections and slides the binary at load time in 4 KB pages, so it gets 4 KB.
// On Windows COFF aligns pieces relative to the start of .text, which is itself only 4 KB aligned, so it gets 4 KB:
// the anchor is .text$j8a and threaded .text$j8b, as the linker sorts the pieces of .text by the name after `$`.
// 4 KB still fixes the low 12 bits of every address in it, which are what branch predictors and instruction fetch
// index by.
// Stable Rust has no attribute for the alignment of a function. Other targets are not pinned. tests/layout.rs checks
// the pin.
#[cfg(target_vendor = "apple")]
const PIN: usize = if cfg!(target_arch = "aarch64") { 16 << 10 } else { 4 << 10 };
#[cfg(target_vendor = "apple")]
core::arch::global_asm!(
    ".section __TEXT,__j8hot,regular,pure_instructions",
    ".p2align {shift}",
    "j8_hot_anchor:",
    ".space {pin}",
    ".no_dead_strip j8_hot_anchor",
    ".text",
    shift = const PIN.trailing_zeros(),
    pin = const PIN,
);
#[cfg(target_os = "linux")]
const PIN: usize = 16 << 10;
#[cfg(target_os = "linux")]
core::arch::global_asm!(
    ".section j8hot,\"axR\",%progbits",
    ".p2align {shift}",
    ".space {pin}",
    ".text",
    shift = const PIN.trailing_zeros(),
    pin = const PIN,
);
#[cfg(target_os = "windows")]
const PIN: usize = 4 << 10;
#[cfg(target_os = "windows")]
core::arch::global_asm!(
    ".section .text$j8a,\"xr\"",
    ".p2align {shift}",
    ".space {pin}",
    ".text",
    shift = const PIN.trailing_zeros(),
    pin = const PIN,
);
impl Executor<'_> {
    #[cfg_attr(target_vendor = "apple", unsafe(link_section = "__TEXT,__j8hot,regular,pure_instructions"))]
    #[cfg_attr(target_os = "linux", unsafe(link_section = "j8hot"))]
    #[cfg_attr(target_os = "windows", unsafe(link_section = ".text$j8b"))]
    pub fn threaded<'scope>(cx: &mut Cx<'_, 'scope, '_, '_, '_>) -> Exit<'scope> {
        if cx.exe.tier.is_some() {
            if cx.st.f().pc == 0 {
                if let Entered::Throw(e) = tier_enter(cx) {
                    return Exit::Throw(e);
                }
            } else if cx.loaded.tier.get() != 0
                && let Some(t) = &cx.exe.tier
            {
                let pc = cx.st.f().pc;
                let raw = cx.exe.raw_frame(cx.a.stop);
                let r = t.resume(&mut crate::Entry { exe: cx.exe, a: cx.a, st: cx.st, budget: cx.budget }, pc);
                drop(raw);
                match r {
                    crate::Tiered::Threw(e) => return Exit::Throw(e),
                    crate::Tiered::Resumed => {
                        let f = *cx.st.f();
                        cx.set_loaded(unsafe { f.loaded.get() });
                    }
                    crate::Tiered::Interpret => {}
                }
            }
        }
        let st = &mut *cx.st;
        let pc = &raw const cx.prepared.insns[st.f().pc];
        let regs = st.regs.as_mut_ptr().wrapping_add(st.f().base);
        let acc = st.acc;
        #[cfg(tail_calls)]
        {
            (unsafe { (*pc).handler.get() })(cx, pc, regs, acc)
        }
        #[cfg(not(tail_calls))]
        {
            let (mut pc, mut regs, mut acc) = (pc, regs, acc);
            loop {
                let s = dispatch(cx, pc, regs, acc);
                if !s.on {
                    return cx.exit.take().unwrap_or(Exit::Frame);
                }
                (pc, regs, acc) = (s.pc, s.regs, s.acc);
            }
        }
    }
}
