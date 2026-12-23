use alloc::boxed::Box;
use alloc::vec::Vec;
use j8codegen::sysv;

use j8executor::{DeoptFrame, Entry, Executor};
use j8framework::{Error, ObjectData, Scope, Slot as PropSlot, Value, ValueBits};

use crate::js::{Deopt, Jit, Src};
use j8codegen::{RESUMED, Reason, THREW};
use j8ir::{ARGS_WORDS, BUF_WORDS, CONTEXT_TAG, Element, INT_TAG, OBJECT_TAG, Shared};
use j8ir::{Helper, Rep, Slot, Store};

/// The bytecode instructions machine code runs before it asks the runtime again.
pub const BUDGET_CHUNK: i64 = 8192;

pub const DEPTH_LIMIT: u64 = 2000;

pub const NATIVE_STACK: u64 = 1 << 20;

#[cfg(windows)]
pub(crate) const STACK_MARGIN: u64 = NATIVE_STACK / 4;

/// The native code of a function: the context, the callee, its receiver and three arguments.
pub type NativeFn = j8codegen::sysv!(unsafe fn(*mut Ctx, u64, u64, u64, u64, u64) -> u64);

#[repr(C)]
pub struct Ctx {
    /// What machine code reads and writes, at the offsets it names.
    shared: Shared,
    pub entry: *mut core::ffi::c_void,
    pub exe: *const core::ffi::c_void,
    pub scope: *mut core::ffi::c_void,
    pub jit: *const Jit,
    pub error: Option<Error>,
    /// Set when a deopt of the outermost native frame handed its frames back to the interpreter that entered it,
    /// so `run_native` resumes there instead of taking the native code's return value.
    pub resumed: bool,
    /// The frame of the outermost native function, once it is entered.
    outermost: u64,
    /// What the budget was when what machine code used was last settled.
    granted: i64,
    /// What machine code used since it was entered, as far as it is settled.
    used: i64,
}

impl Ctx {
    /// Hands what machine code used to the executor, which charges it to the running execution.
    pub fn settle(&mut self, exe: &Executor) {
        let used = self.granted - self.budget;
        exe.owe(usize::try_from(used).unwrap_or(0));
        self.used += used;
        self.granted = self.budget;
    }

    /// The steps machine code took since it was entered, once they are settled.
    pub fn steps(&self) -> u64 {
        u64::try_from(self.used).unwrap_or(0)
    }

    fn grant(&mut self) {
        self.budget = BUDGET_CHUNK;
        self.granted = BUDGET_CHUNK;
    }

    /// Has the next poll ask the runtime; what was used stays noted.
    fn poll_soon(&mut self) {
        self.granted -= self.budget;
        self.budget = 0;
    }

    pub fn new(e: &mut Entry<'_, '_, '_, '_, '_>, jit: &Jit) -> Box<Ctx> {
        let entry: *mut core::ffi::c_void = core::ptr::from_mut(e).cast();
        let exe = e.executor();
        let mut c = Self::bare(exe, e.scope(), jit);
        c.entry = entry;
        c
    }

    pub fn bare(exe: &Executor, a: &mut Scope<'_, '_>, jit: &Jit) -> Box<Ctx> {
        let exe: *const core::ffi::c_void = core::ptr::from_ref(exe).cast();
        let agent: *mut core::ffi::c_void = core::ptr::from_mut(a).cast();
        if let Some(mut c) = jit.spare_ctx() {
            c.grant();
            c.used = 0;
            c.pending = 0;
            c.refresh_ptrs(a);
            c.acc = ValueBits::UNDEFINED;
            c.epoch = jit.bump();
            c.miss = 0;
            c.stack_floor = jit.stack_floor();
            c.entry = core::ptr::null_mut();
            c.exe = exe;
            c.scope = agent;
            c.error = None;
            c.resumed = false;
            c.outermost = 0;
            return c;
        }
        let mut c = Box::new(Ctx {
            shared: Shared {
                budget: BUDGET_CHUNK,
                pending: 0,
                global: 0,
                script_scope: 0,
                object_proto: 0,
                ret: 0,
                ret_pc: 0,
                acc: ValueBits::UNDEFINED,
                exit: 0,
                limit: DEPTH_LIMIT,
                epoch: jit.bump(),
                miss: 0,
                stack_floor: jit.stack_floor(),
                array_proto: 0,
                indexed_cache: 0,
                string_proto: 0,
                chars: 0,
                empty: 0,
                args: [0; ARGS_WORDS],
                buf: [0; BUF_WORDS],
            },
            entry: core::ptr::null_mut(),
            exe,
            scope: agent,
            jit,
            error: None,
            resumed: false,
            outermost: 0,
            granted: BUDGET_CHUNK,
            used: 0,
        });
        c.refresh_ptrs(a);
        c
    }

    /// Readies the context for one more call from a native, in `a`.
    pub fn again(&mut self, a: &mut Scope<'_, '_>) {
        self.scope = core::ptr::from_mut(a).cast();
        self.grant();
        self.pending = 0;
        self.miss = 0;
    }

    /// Has the next native function to be entered noted as the outermost one: no frame is above this floor, so its
    /// stack check asks `j8_enter`.
    pub fn expect_outermost(&mut self) {
        self.stack_floor = u64::MAX;
    }

    pub fn refresh_ptrs(&mut self, a: &Scope<'_, '_>) {
        let addr = |o: j8framework::JsObject| Value::Object(o).bits() & ValueBits::PAYLOAD;
        self.global = addr(a.context.global);
        self.script_scope = addr(a.context.script_scope);
        self.object_proto = addr(a.context.object_proto);
        self.array_proto = addr(a.context.array_proto);
        self.indexed_cache = a.context.indexed_cache_addr();
        self.string_proto = addr(a.context.string_proto);
        self.chars = a.context.chars.as_ptr() as usize as u64;
        self.empty = Value::String(a.context.empty).bits() & ValueBits::PAYLOAD;
    }

    pub unsafe fn parts<'a>(&mut self) -> (&'a Executor<'a>, &'a mut Scope<'a, 'a>) {
        unsafe { (&*self.exe.cast(), &mut *self.scope.cast()) }
    }

    pub unsafe fn entry<'a>(&mut self) -> &'a mut Entry<'a, 'a, 'a, 'a, 'a> {
        unsafe { &mut *self.entry.cast() }
    }

    fn jit<'a>(&self) -> &'a Jit {
        unsafe { &*self.jit }
    }

    fn fail(&mut self, e: Error) -> u64 {
        self.pending = 1;
        self.error = Some(e);
        0
    }

    /// Has the machine code leave as if the call had thrown: what was called is handed over.
    fn handed(&mut self) -> u64 {
        self.pending = 1;
        0
    }

    /// Calls `f` for machine code.
    fn call<'a>(&mut self, f: Value<'a>, this: Value<'a>, args: &[Value<'a>]) -> u64 {
        let (exe, a) = unsafe { self.parts() };
        let r = if self.entry.is_null() { a.call(f, this, args).map(Some) } else { unsafe { self.entry() }.call(f, this, args) };
        if a.stop.is_set() || exe.owes_much() {
            // As after a helper: the call may have asked for a collection that its own frames could not serve, so poll at the next back edge
            self.poll_soon();
        }
        self.epoch = self.jit().bump();
        match r {
            Ok(Some(v)) => v.bits(),
            Ok(None) => self.handed(),
            Err(err) => self.fail(err),
        }
    }
}

impl core::ops::Deref for Ctx {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.shared
    }
}

impl core::ops::DerefMut for Ctx {
    fn deref_mut(&mut self) -> &mut Shared {
        &mut self.shared
    }
}

unsafe fn val<'scope>(w: u64) -> Value<'scope> {
    unsafe { Value::from_bits(w) }
}

/// The value of a word as machine code passes it.
#[expect(clippy::cast_possible_truncation, reason = "the i32 is the low half")]
pub(crate) unsafe fn passed<'scope>(w: u64) -> Value<'scope> {
    if w & !ValueBits::PAYLOAD == INT_TAG { Value::Number(f64::from(w as i32)) } else { unsafe { val(w) } }
}

#[expect(clippy::cast_possible_truncation, reason = "an i32 sign-extended to 64 bits")]
unsafe fn boxed<'scope>(rep: Rep, bits: u64) -> Value<'scope> {
    let v = match rep {
        Rep::I32 => Value::Number(f64::from(bits as i64 as i32)),
        Rep::F64 => Value::Number(f64::from_bits(bits)),
        Rep::Bool => Value::Bool(bits & 1 != 0),
        Rep::Ptr => unsafe { val(bits | OBJECT_TAG) },
        // No context is undefined, as the interpreter keeps it: a context word with a null address reads as none but the
        // collector, which takes every word at or above WORD_POINTER_MIN for a pointer, would follow it
        Rep::Ctx if bits & ValueBits::PAYLOAD == 0 => Value::Undefined,
        Rep::Ctx => unsafe { val(bits | CONTEXT_TAG) },
        Rep::Word | Rep::None => unsafe { passed(bits) },
        Rep::I64 | Rep::F32 => unreachable!("a number only WebAssembly has"),
    };
    debug_assert!(!v.is_pointer() || v.bits() & ValueBits::PAYLOAD != 0, "a tagged null: {rep:?} {bits:#x}");
    v
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_helper(ctx: *mut Ctx, id: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
        dispatch(ctx, id, a, b, c, d)
    }
}

sysv! {
    /// `j8_helper` for `Helper::Alloc`. No script runs in it, and the collection it may ask for is the poll's to make: globals that were cached still hold.
    #[unsafe(no_mangle)]
    pub fn j8_alloc(ctx: *mut Ctx, id: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
        let ctx = unsafe { &mut *ctx };
        let jit = ctx.jit();
        let (Helper::Alloc(k), n) = jit.call(id) else { unreachable!("machine code calls it to make an object") };
        let (exe, s) = unsafe { ctx.parts() };
        let few = [a, b, c, d];
        let ops = if n > few.len() { &ctx.args[..n] } else { &few[..n] };
        let proto = unsafe { val(ops[0] | OBJECT_TAG) }.as_object();
        let o = ObjectData::ordinary(s.mc, proto, n - 1);
        if let Some(shape) = jit.shape(k) {
            o.fill(s.mc, unsafe { shape.handle() }, ops[1..].iter().map(|&w| PropSlot::Data(unsafe { passed(w) })));
        }
        if s.stop.is_set() || exe.owes_much() {
            // As after another helper
            ctx.poll_soon();
        }
        Value::Object(o).bits() & ValueBits::PAYLOAD
    }
}

sysv! {
    /// Stores a word in a heap cell through the collector's barrier. That takes no memory of the heap, so it cannot ask for a collection or cross the limit.
    #[unsafe(no_mangle)]
    pub fn j8_store(ctx: *mut Ctx, cell: u64, word: u64) -> u64 {
        let (_, s) = unsafe { (*ctx).parts() };
        let cell = unsafe { &*(cell as usize as *const j8framework::ValueCell<'_>) };
        cell.set(s.mc, unsafe { passed(word) });
        0
    }
}

/// The native code of the function a call is of and the words to enter it with. `None` when the interpreter has to make the call: there is
/// no code yet, it is no function, a primitive receiver is to be wrapped, or it is given arguments its code does not take.
#[inline]
fn compiled(ctx: &Ctx, n: usize, [a, b, c, d]: [u64; 4]) -> Option<(usize, [u64; 5])> {
    let in_context = n > 4;
    // First, as a host's function goes no further
    let callee = if in_context { ctx.args[0] } else { a };
    let target = ctx.jit().native_code(unsafe { passed(callee) }.as_object()?.closure()?.func)?;
    if n > 5 && target.has_more {
        return None;
    }
    let mut this = if in_context { ctx.args[1] } else { b };
    if target.wraps_this {
        match this {
            ValueBits::UNDEFINED | ValueBits::NULL => this = ctx.global | OBJECT_TAG,
            _ => _ = unsafe { passed(this) }.as_object()?,
        }
    }
    let none = ValueBits::UNDEFINED;
    let args = match n {
        2 => [none; 3],
        3 => [c, none, none],
        4 => [c, d, none],
        _ => [ctx.args[2], ctx.args[3], ctx.args[4]],
    };
    Some((target.code, [callee, this, args[0], args[1], args[2]]))
}

fn dispatch(ctx: *mut Ctx, id: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    let at = ctx;
    let ctx = unsafe { &mut *at };
    let jit = ctx.jit();
    let (h, n) = jit.call(id);
    if h == Helper::Call {
        if let Some((code, [callee, this, a0, a1, a2])) = compiled(ctx, n, [a, b, c, d]) {
            // As `Op::CallJit` does it: the callee charges what it runs, and says in the context when it throws
            return unsafe { passed(core::mem::transmute::<usize, NativeFn>(code)(at, callee, this, a0, a1, a2)) }.bits();
        }
        jit.reach(ctx.epoch);
        let (few, many);
        let words = if n > 4 {
            many = ctx.args;
            &many[..n]
        } else {
            few = [a, b, c, d];
            &few[..n]
        };
        // What a call takes are values: a value is its word
        let values = unsafe { core::slice::from_raw_parts(words.as_ptr().cast::<Value<'_>>(), n) };
        return ctx.call(values[0], values[1], &values[2..]);
    }
    jit.reach(ctx.epoch);
    let mut buf = [0u64; ARGS_WORDS];
    if n > 4 {
        buf[..n].copy_from_slice(&ctx.args[..n]);
    } else {
        buf[..4].copy_from_slice(&[a, b, c, d]);
    }
    let ops = &buf[..n.min(ARGS_WORDS)];
    let (exe, a) = unsafe { ctx.parts() };
    let mut keep = false;
    let r = helper(jit, exe, a, h, ops, ctx.epoch, &mut keep);
    if a.stop.is_set() || exe.owes_much() {
        // As in the interpreter: what the helper allocated may have asked for a collection or crossed the heap
        // limit, and the next poll serves that instead of the poll after up to BUDGET_CHUNK more instructions
        ctx.poll_soon();
    }
    if !keep && !matches!(h, Helper::ModF | Helper::ToBoolean | Helper::CreateClosure(..) | Helper::CreateContext(..) | Helper::ObjectLiteral(..) | Helper::Constant(..) | Helper::GlobalProbe(_)) {
        ctx.epoch = jit.bump();
    }
    if let (Helper::GlobalProbe(_), Ok(GLOBAL_MISS)) = (h, &r) {
        ctx.miss = 1;
        return 0;
    }
    match r {
        Ok(w) => w,
        Err(err) => ctx.fail(err),
    }
}

const GLOBAL_MISS: u64 = u64::MAX;

fn pack(out: j8framework::FastOut, v: Value<'_>) -> u64 {
    match out {
        j8framework::FastOut::Number => v.as_number().unwrap_or(f64::NAN).to_bits(),
        j8framework::FastOut::Bool => u64::from(v.bits() == ValueBits::TRUE),
        j8framework::FastOut::Value => v.bits(),
    }
}

fn direct<'scope>(a: &mut Scope<'scope, '_>, index: u32, out: j8framework::FastOut, ops: &[u64], keep: &mut bool) -> Result<u64, Error> {
    let v = |i: usize| unsafe { val::<'scope>(ops.get(i).copied().unwrap_or(ValueBits::UNDEFINED)) };
    let this = v(1);
    let callee = v(0).as_object().and_then(|o| o.native());
    let entry = a.context.fast_builtins.get().get(usize::try_from(index).unwrap_or(usize::MAX));
    let call = entry.filter(|e| callee.is_some_and(|n| core::ptr::fn_addr_eq(n.f, e.native))).map(|e| e.call);
    let got = match call {
        Some(j8framework::FastCall::A0(f)) if ops.len() == 2 => f(a, this),
        Some(j8framework::FastCall::A1(f)) if ops.len() == 3 => f(a, this, v(2)),
        Some(j8framework::FastCall::A2(f)) if ops.len() == 4 => f(a, this, v(2), v(3)),
        _ => None,
    };
    let value = match got {
        Some(value) => {
            *keep = true;
            value
        }
        None => {
            let mut args = [Value::Undefined; ARGS_WORDS];
            let n = ops.len().saturating_sub(2);
            for (i, x) in args.iter_mut().enumerate().take(n) {
                *x = v(2 + i);
            }
            a.call(v(0), this, &args[..n])?
        }
    };
    Ok(pack(out, value))
}

fn helper<'scope>(jit: &Jit, exe: &Executor, a: &mut Scope<'scope, '_>, h: Helper, ops: &[u64], epoch: u64, keep: &mut bool) -> Result<u64, Error> {
    let v = |i: usize| unsafe { val::<'scope>(ops.get(i).copied().unwrap_or(ValueBits::UNDEFINED)) };
    Ok(match h {
        Helper::Call => unreachable!("`dispatch` makes calls"),
        Helper::Construct => {
            let args: Vec<Value<'scope>> = (2..ops.len()).map(v).collect();
            a.construct(v(0), &args, v(1))?.bits()
        }
        Helper::GetNamed(f, k, pc) => exe.jit_function(f).get_named(a, pc as usize, v(0), k as usize)?.bits(),
        Helper::SetNamed(f, k, pc, store) => {
            let f = exe.jit_function(f);
            match (store, v(0).as_object()) {
                (Store::Define, Some(o)) => f.define_named(a, pc as usize, o, k as usize, v(1))?,
                _ => f.set_named(a, pc as usize, v(0), k as usize, v(1), store != Store::Sloppy)?,
            }
            0
        }
        Helper::CreateClosure(f, k) => Value::Object(exe.jit_create_closure(a, f, k as usize, v(0).as_context())).bits(),
        Helper::CreateContext(shape, n) => Value::context(j8framework::Env::context(n as usize, Value::Undefined, v(0).as_context(), Some(shape), None).alloc(a.mc)).bits(),
        Helper::ObjectLiteral(f, k) => Value::Object(exe.jit_object_literal(a, f, k as usize)).bits(),
        Helper::RegExpLiteral(f, pat, bits) => exe.jit_regexp_literal(a, f, pat as usize, u16::try_from(bits).unwrap_or(0))?.bits(),
        Helper::ArrayLiteral(f, k) => exe.jit_array_literal(a, f, k as usize)?.bits(),
        Helper::EmptyArray => Value::Object(a.array(Vec::new())).bits(),
        Helper::DefineKeyed(named) => {
            Executor::jit_define_keyed(a, v(0), v(1), v(2), named)?;
            0
        }
        Helper::Constant(f, k) => match exe.jit_function(f).constant(k as usize) {
            Some(j8bytecode::Constant::String(s)) => Value::String(a.constant_string(f.0, k, s)).bits(),
            Some(j8bytecode::Constant::Utf16(u)) => Value::String(a.constant_units(f.0, k, u)).bits(),
            _ => exe.jit_constant(a, f, k as usize).bits(),
        },
        Helper::Concat => {
            let (value, keep_epoch) = a.concat_add(v(0), v(1))?;
            *keep = keep_epoch;
            value.bits()
        }
        Helper::ModF => {
            let (x, y) = (Value::Number(f64::from_bits(ops[0])), Value::Number(f64::from_bits(ops[1])));
            a.binary(j8framework::BinaryOp::Rem, x, y)?.as_number().unwrap_or(f64::NAN).to_bits()
        }
        Helper::ToBoolean => u64::from(a.to_boolean(v(0))),
        Helper::LoadGlobal(f, pc, inside_typeof) => exe.jit_global_load(a, f, pc as usize, inside_typeof)?.bits(),
        Helper::StoreGlobal(f, pc) => {
            exe.jit_global_store(a, f, pc as usize, v(0))?;
            0
        }
        Helper::GlobalProbe(k) => {
            let (f, _, pc, expect) = jit.site(k);
            let v = exe.jit_global_load(a, f, pc as usize, false)?;
            if let Some(want) = expect
                && v.as_object().and_then(|o| o.closure()).is_none_or(|c| c.func != want)
            {
                return Ok(GLOBAL_MISS);
            }
            if !exe.jit_global_is_let(a, f, pc as usize) {
                unsafe {
                    let cache = ops[0] as usize as *mut u64;
                    cache.write(epoch);
                    cache.add(1).write(v.bits());
                }
            }
            v.bits()
        }
        Helper::Binary(op) => a.binary(op, v(0), v(1))?.bits(),
        Helper::GetKeyed(f, pc, element) => {
            if element == Element::Unknown {
                exe.jit_function(f).record_element(pc as usize, v(0), v(1));
            }
            a.get_keyed(v(0), v(1))?.bits()
        }
        Helper::SetKeyed(f, pc, strict, element) => {
            if element == Element::Unknown {
                exe.jit_function(f).record_element(pc as usize, v(0), v(1));
            }
            a.put_keyed(v(0), v(1), v(2), strict)?;
            0
        }
        Helper::Unary(op) => a.unary(op, v(0))?.bits(),
        Helper::Increment(n) => a.increment(v(0), n)?.bits(),
        Helper::ToNumeric => match a.to_numeric(v(0))? {
            j8framework::Numeric::Number(n) => Value::from(n).bits(),
            j8framework::Numeric::BigInt(b) => Value::BigInt(b).bits(),
        },
        Helper::LooseEquals => u64::from(a.loose_equals(v(0), v(1))?),
        Helper::InstanceOf => u64::from(a.instance_of(v(0), v(1))?),
        Helper::Compare(op) => u64::from(a.compare(op, v(0), v(1))?),
        Helper::StrictEquals => u64::from(a.compare(j8framework::CompareOp::StrictEq, v(0), v(1))?),
        Helper::Direct(index, out) => return direct(a, index, out, ops, keep),
        Helper::InlinePush(index) => return direct(a, index, j8framework::FastOut::Number, ops, keep),
        Helper::Alloc(_) => unreachable!("j8_alloc makes objects"),
    })
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_poll(ctx: *mut Ctx) -> u64 {
        poll(ctx)
    }
}

fn poll(ctx: *mut Ctx) -> u64 {
    let ctx = unsafe { &mut *ctx };
    let (exe, a) = unsafe { ctx.parts() };
    ctx.settle(exe);
    ctx.grant();
    if ctx.entry.is_null() {
        exe.owe_nested(a, 0);
        return u64::from(a.stop.is_set());
    }
    let e = unsafe { ctx.entry() };
    u64::from(e.halts())
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_enter(ctx: *mut Ctx, frame: u64) -> u64 {
        enter(ctx, frame)
    }
}

/// A native function whose frame is below the stack's floor: whether it is too deep.
fn enter(ctx: *mut Ctx, frame: u64) -> u64 {
    let ctx = unsafe { &mut *ctx };
    if ctx.stack_floor == u64::MAX {
        ctx.outermost = frame;
        ctx.stack_floor = ctx.jit().stack_floor();
    }
    u64::from(frame < ctx.stack_floor)
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_deopt(ctx: *mut Ctx, frame: u64) -> u64 {
        deopt(ctx, frame)
    }
}

fn deopt(ctx: *mut Ctx, frame: u64) -> u64 {
    let ctx = unsafe { &mut *ctx };
    let jit = ctx.jit();
    jit.reach(ctx.epoch);
    let d = jit.deopt(ctx.exit);
    let mut entry = (!ctx.entry.is_null()).then(|| unsafe { ctx.entry() });
    let handed = entry.as_ref().is_some_and(|e| e.has_handed());
    assert!(!handed || d.reason == Reason::Throw, "only a call hands over");
    let reason = if handed { Reason::Handed } else { d.reason };
    // An instruction that threw or called has run; one that machine code leaves at runs again and is charged then.
    ctx.budget -= i64::from(d.state().owed) + i64::from(d.reason == Reason::Throw);
    let (exe, a) = unsafe { ctx.parts() };
    jit.learn(exe, &d, reason);
    let frames = frames(a, ctx, &d);
    ctx.epoch = jit.bump();
    let throw = if reason == Reason::Throw { ctx.error.take() } else { None };
    // When the frame that deopts is the outermost native one, an interpreter entered it. Its frames then go
    // back to that interpreter, as an Enter or OSR deopt's do, rather than into a nested execute: the interpreter
    // is not beneath a raw frame there, so it can serve the collection or interrupt the poll stopped for.
    if d.native
        && frame == ctx.outermost
        && let Some(e) = entry
    {
        e.resume(frames);
        ctx.resumed = true;
        ctx.error = throw;
        return 0;
    }
    if d.native {
        if let Some(e) = &mut entry
            && (handed || reason == Reason::Poll && e.hands_over())
        {
            // The code that called this one leaves in turn
            return match e.hand_over(frames) {
                Ok(()) => ctx.handed(),
                Err(err) => ctx.fail(err),
            };
        }
        ctx.pending = 0;
        let thrown = match throw {
            Some(Error::Exception) => Some(a.take_exception()),
            Some(other) => return ctx.fail(other),
            None => None,
        };
        let r = match entry {
            Some(e) => e.resume_called(frames, thrown),
            None => exe.resume_frames(a, frames, thrown).map(Some),
        };
        if d.reason == Reason::Poll || a.stop.is_set() {
            // What these frames could not serve is for the caller's next poll, which the budget granted here would put off
            ctx.poll_soon();
        }
        return match r {
            Ok(Some(v)) => v.bits(),
            Ok(None) => ctx.handed(),
            Err(err) => ctx.fail(err),
        };
    }
    let e = unsafe { ctx.entry() };
    e.resume(frames);
    match throw {
        Some(err) => {
            ctx.error = Some(err);
            THREW as u64
        }
        None => RESUMED as u64,
    }
}

fn frames<'scope>(a: &mut Scope<'scope, '_>, ctx: &Ctx, d: &Deopt) -> Vec<DeoptFrame<'scope>> {
    let st = d.state();
    let mut objs: Vec<Value<'scope>> = Vec::with_capacity(st.objects.len());
    let get = |v: u32| -> Value<'scope> {
        let (rep, src) = d.value(v);
        let bits = match src {
            Src::Buf(i) => ctx.buf[i as usize],
            Src::Const(b) => b,
        };
        unsafe { boxed(rep, bits) }
    };
    let slot = |objs: &[Value<'scope>], s: &Slot| -> Value<'scope> {
        match s {
            Slot::Value(v) => get(*v),
            Slot::Virtual(i) => objs[*i as usize],
        }
    };
    for o in &st.objects {
        let proto = get(o.proto).as_object();
        let fields: Vec<Value<'scope>> = o.fields.iter().map(|s| slot(&objs, s)).collect();
        let ob = ObjectData::ordinary(a.mc, proto, fields.len());
        if let Some(s) = &o.shape {
            ob.fill(a.mc, unsafe { s.handle() }, fields.into_iter().map(PropSlot::Data));
        }
        objs.push(Value::Object(ob));
    }
    let slot = |s: &Slot| slot(&objs, s);
    for (c, idx, s) in &st.writes {
        let env = get(*c);
        let env = unsafe { val::<'scope>((env.bits() & ValueBits::PAYLOAD) | CONTEXT_TAG) }.as_context();
        if let Some(env) = env {
            j8framework::Env::set(env, a.mc, *idx as usize, slot(s));
        }
    }
    st.frames
        .iter()
        .map(|f| DeoptFrame {
            func: f.func,
            pc: f.pc as usize,
            regs: f.regs.iter().map(slot).collect(),
            argc: if f.argc == u32::MAX { usize::MAX } else { f.argc as usize },
            construct: f.construct.as_ref().map(|(n, t)| (slot(n), slot(t))),
        })
        .collect()
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_interp(ctx: *mut Ctx, callee: u64, this: u64, a0: u64, a1: u64, a2: u64) -> u64 {
        interp(ctx, callee, this, a0, a1, a2)
    }
}

fn interp(ctx: *mut Ctx, callee: u64, this: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let ctx = unsafe { &mut *ctx };
    let jit = ctx.jit();
    jit.reach(ctx.epoch);
    let (exe, a) = unsafe { ctx.parts() };
    let (f, t, args) = unsafe { (val(callee), passed(this), [passed(a0), passed(a1), passed(a2)]) };
    if let Some(c) = f.as_object().and_then(|o| o.closure()) {
        jit.native_hot(exe, a, c.func);
    }
    let n = f.as_object().and_then(|o| o.closure()).map_or(3, |c| exe.jit_function(c.func).params()).min(3);
    ctx.call(f, t, &args[..n])
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
}

#[cfg(windows)]
pub(crate) fn stack_low() -> u64 {
    let mut low = 0usize;
    let mut high = 0usize;
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    u64::try_from(low).unwrap_or(u64::MAX)
}
