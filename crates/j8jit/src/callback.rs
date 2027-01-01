//! A JavaScript function that a native calls again and again (`Array.prototype.sort`), run as machine code straight from
//! there: no frame of the interpreter is opened, and one context serves all the calls.

use alloc::boxed::Box;
use core::ptr::NonNull;

use j8executor::Executor;
use j8framework::{Callback, Error, FuncId, Scope, Value, ValueBits};

use crate::js::Jit;
use crate::js_source::NATIVE_ARGS;
use crate::runtime::{self, Ctx, NativeFn};

pub struct NativeCallback {
    jit: *const Jit,
    /// The `Executor` that calls it.
    exe: *const core::ffi::c_void,
    func: FuncId,
    /// Its native code, as of `Jit::installs`.
    code: Option<usize>,
    installs: u64,
    /// Made for the first call that runs machine code.
    ctx: Option<Box<Ctx>>,
    /// What the context was last brought up to: the epoch of the globals and the collection.
    epoch: u64,
    generation: u64,
}

impl NativeCallback {
    pub fn prepare<'scope>(jit: &Jit, exe: &Executor<'_>, a: &Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> Option<Callback<'scope>> {
        let closure = callee.as_object()?.closure()?;
        let f = exe.jit_closure_function(&closure);
        if f.params() > NATIVE_ARGS || !f.plain() || !jit.may_be_native(f.id()) {
            return None;
        }
        let receiver = match this.bits() {
            _ if !f.wraps_this() => this,
            ValueBits::UNDEFINED | ValueBits::NULL => Value::Object(a.context.global),
            // A primitive is wrapped anew by each call
            _ => Value::Object(this.as_object()?),
        };
        let me = Box::new(Self { jit, exe: core::ptr::from_ref(exe).cast(), func: f.id(), code: None, installs: u64::MAX, ctx: None, epoch: 0, generation: a.mc.generation() });
        Some(Callback { callee, this: receiver, run: Some(Self::run), arity: f.params(), env: Box::into_raw(me).cast(), release: Some(Self::release), quiet: core::cell::Cell::new(false) })
    }

    unsafe fn release(env: *mut ()) {
        let me = unsafe { Box::from_raw(env.cast::<Self>()) };
        if let Some(ctx) = me.ctx {
            unsafe { &*me.jit }.recycle(ctx);
        }
    }

    /// Declines while there is no machine code, so that the calls are counted and it is compiled, and while the interpreter has
    /// something to serve: a stop, or a collection where the native allows one.
    unsafe fn run<'scope>(a: &mut Scope<'scope, '_>, cb: &Callback<'scope>, args: &[Value<'scope>]) -> Option<Result<Value<'scope>, Error>> {
        let me = unsafe { &mut *cb.env.cast::<Self>() };
        let jit = unsafe { &*me.jit };
        if me.installs != jit.installs() {
            me.installs = jit.installs();
            me.code = jit.native_code(me.func).map(|t| t.code);
        }
        let stopped = a.stop.halts() || a.gc_safe.get() && a.stop.is_set();
        let Some(code) = me.code.filter(|_| !stopped && Jit::stack_room(a)) else {
            me.epoch = 0;
            return None;
        };
        let safe = a.gc_safe.replace(false);
        let exe = unsafe { &*me.exe.cast::<Executor<'_>>() };
        let ctx = me.ctx.get_or_insert_with(|| Ctx::bare(exe, a, jit));
        if me.generation != a.mc.generation() {
            me.generation = a.mc.generation();
            ctx.refresh_ptrs(a);
        }
        if !cb.quiet.get() || me.epoch != jit.epoch() {
            ctx.epoch = jit.bump();
        }
        let word = |i: usize| args.get(i).filter(|_| i < cb.arity).map_or(ValueBits::UNDEFINED, |v| v.bits());
        let words = [word(0), word(1), word(2)];
        let r = exe.jit_call(a, me.func, safe, |a| {
            ctx.again(a);
            let context: *mut Ctx = &raw mut **ctx;
            exe.jit_running(NonNull::from(&mut **ctx).cast(), false, || unsafe {
                let code: NativeFn = core::mem::transmute::<usize, NativeFn>(code);
                code(context, cb.callee.bits(), cb.this.bits(), words[0], words[1], words[2])
            })
        });
        let r = match r {
            Ok(r) => r,
            Err(e) => return Some(Err(e)),
        };
        ctx.settle(exe);
        jit.reach(ctx.epoch);
        me.epoch = jit.epoch();
        if let Some(frames) = ctx.handed_over() {
            me.epoch = 0;
            return Some(exe.resume_frames(a, frames, None));
        }
        if exe.owes_much() {
            // No execution that would look is around the calls
            exe.owe_nested(a, 0);
        }
        Some(if ctx.pending == 0 { Ok(unsafe { runtime::passed(r) }) } else { Err(ctx.error.take().unwrap_or(Error::Terminated)) })
    }
}
