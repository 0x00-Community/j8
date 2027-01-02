use crate::ScopeLocal;
use crate::ValueKind;
use crate::limits::Judge;
use alloc::vec::Vec;

use crate::{Collect, Mutation};

use crate::{Context, Error, JsObject, Platform, Profiler, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeKind {
    Eval,
    StrictEval,
    Script,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Collect)]
#[collect(require_static)]
pub enum Resume {
    Next,
    Throw,
    Return,
}

impl Resume {
    pub const ALL: [Resume; 3] = [Resume::Next, Resume::Throw, Resume::Return];
}

impl From<Resume> for f64 {
    fn from(m: Resume) -> f64 {
        match m {
            Resume::Next => 0.0,
            Resume::Return => 1.0,
            Resume::Throw => 2.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Step<'scope> {
    Yield(Value<'scope>),
    Await(Value<'scope>),
    Done(Value<'scope>),
}

pub trait Invoke<'scope> {
    fn call(&self, agent: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error>;

    fn construct(&self, agent: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error>;

    fn eval_code(&self, agent: &mut Scope<'scope, '_>, src: &str, kind: CodeKind, hidden: bool) -> Result<Value<'scope>, Error>;

    /// Load and evaluate an ES module synchronously, returning its namespace object (`require(esm)`).
    /// Fails if the graph uses top-level `await` or cannot complete synchronously.
    fn require_module(&self, agent: &mut Scope<'scope, '_>, _path: &str, _text: &str) -> Result<crate::JsObject<'scope>, Error> {
        Err(agent.throw(crate::ErrorKind::Type, "require_module is not supported by this executor"))
    }

    fn constructs(&self, closure: &crate::Closure<'scope>) -> bool;

    /// Whether it is a plain function of code that is not strict.
    fn is_sloppy_function(&self, closure: &crate::Closure<'scope>) -> bool;

    fn resume(&self, agent: &mut Scope<'scope, '_>, coroutine: crate::JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error>;

    fn callback(&self, _agent: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> Callback<'scope> {
        Callback::from((callee, this))
    }

    fn capture(&self, _agent: &Scope<'scope, '_>, _limit: usize) -> Vec<crate::Captured> {
        Vec::new()
    }

    fn call_site(&self, _agent: &Scope<'scope, '_>, _frame: &crate::Captured) -> crate::CallSite {
        crate::CallSite::default()
    }

    /// What to say when the code that runs takes `value`, null or undefined, apart with a pattern; None when it does not.
    fn taken_apart(&self, _agent: &Scope<'scope, '_>, _value: Value<'scope>) -> Option<alloc::string::String> {
        None
    }

    /// What to say when the code that runs iterates `value` and it cannot be; None when a built-in function does.
    fn iterated(&self, _agent: &Scope<'scope, '_>, _value: Value<'scope>) -> Option<alloc::string::String> {
        None
    }

    /// What `Function.prototype.toString` shows of a script's function; None for one of a host's entry module, which
    /// scripts see as they see the engine's own functions.
    fn source_text(&self, _agent: &Scope<'scope, '_>, _closure: &crate::Closure<'scope>) -> Option<alloc::string::String> {
        None
    }
}

pub type CallbackRun = for<'scope, 'x> unsafe fn(&mut Scope<'scope, 'x>, &Callback<'scope>, &[Value<'scope>]) -> Option<Result<Value<'scope>, Error>>;

pub struct Callback<'scope> {
    pub callee: Value<'scope>,
    pub this: Value<'scope>,
    pub run: Option<CallbackRun>,
    pub code: usize,
    pub arity: usize,
    pub env: *mut (),
    pub release: Option<unsafe fn(*mut ())>,
    pub quiet: core::cell::Cell<bool>,
}

impl<'scope> From<(Value<'scope>, Value<'scope>)> for Callback<'scope> {
    fn from((callee, this): (Value<'scope>, Value<'scope>)) -> Self {
        Self { callee, this, run: None, code: 0, arity: 0, env: core::ptr::null_mut(), release: None, quiet: core::cell::Cell::new(false) }
    }
}

impl Drop for Callback<'_> {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            unsafe { release(self.env) };
        }
    }
}

impl<'scope> Callback<'scope> {
    #[inline]
    pub fn passed(&self) -> Option<usize> {
        self.run.map(|_| self.arity)
    }

    #[inline]
    pub fn call(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.quiet.set(false);
        self.enter(a, args)
    }

    #[inline]
    pub fn again(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.quiet.set(true);
        self.enter(a, args)
    }

    #[inline]
    fn enter(&self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(run) = self.run
            && let Some(r) = unsafe { run(a, self, args) }
        {
            return r;
        }
        let invoke = a.invoke;
        invoke.call(a, self.callee, self.this, args)
    }
}

pub struct Scope<'scope, 'x> {
    pub mc: &'x Mutation<'scope>,
    pub platform: &'x dyn Platform,
    pub profiler: &'x mut Profiler,
    pub context: ScopeLocal<'scope, Context<'scope>>,
    pub new_target: Value<'scope>,
    pub invoke: &'x dyn Invoke<'scope>,
    pub spawned: Option<&'x j8lockfree::Fifo<crate::AsyncJob<'x>>>,
    pub timers: Option<&'x crate::Timers<'x>>,
    pub stop: &'x crate::Termination,
    pub parked: &'x core::cell::RefCell<crate::Parked<'x>>,
    pub(crate) async_waits: &'x crate::backing::wait_async::AsyncWaits<'x>,
    pub spare_regs: Vec<Vec<Value<'scope>>>,
    pub(crate) heap_limit: Option<&'x crate::HeapLimit<'x>>,
    pub(crate) external: &'x alloc::sync::Arc<crate::ExternalMemory>,
    pub(crate) stack_limit: usize,
    pub(crate) allow_atomics_wait: bool,
    pub(crate) joining: Visiting<'scope>,
    pub gc_safe: core::cell::Cell<bool>,
    pub handles: Vec<Value<'scope>>,
    /// What natives go on with that are in [`Scope::keeping`], the innermost last.
    pub kept: Vec<Box<dyn Kept<'scope> + 'scope>>,
    #[cfg(all(target_os = "linux", feature = "crossheap"))]
    pub shares: &'x mut crate::Shares<'x>,
}

/// What a native goes on with once the script it calls returns, when a collection may run under it. The collector reads the values and writes back where they
/// are after it, so that they cost nothing while none runs.
pub trait Kept<'scope> {
    /// Calls `f` with each of them, always in the same order.
    fn each(&mut self, f: &mut dyn FnMut(&mut Value<'scope>));
}

#[derive(Default)]
pub struct Visiting<'scope>(Vec<JsObject<'scope>>);

impl<'scope> Visiting<'scope> {
    pub fn enter(&mut self, o: JsObject<'scope>) -> bool {
        if self.0.iter().any(|&v| ScopeLocal::ptr_eq(v, o)) {
            return false;
        }
        self.0.push(o);
        true
    }

    pub fn leave(&mut self) {
        self.0.pop();
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn can_block(&self) -> bool {
        self.allow_atomics_wait
    }

    /// Throws what a compilation or a load failed with, where a script can catch it.
    pub fn raise(&self, e: Error) -> Error {
        match e {
            Error::Syntax(m) => self.throw(crate::ErrorKind::Syntax, &m),
            Error::Range(m) => self.throw(crate::ErrorKind::Range, &m),
            e => e,
        }
    }

    pub fn check_heap_limit(&self) {
        self.limits().check(self.mc.gc_scope());
    }

    /// Whether what [`Scope::stop`] asks for should be served at the next check, not once the interpreter's budget is spent.
    #[inline]
    pub fn stops_soon(&self) -> bool {
        self.stop.is_set() && (self.stop.is_urgent() || self.heap_limit_pending())
    }

    pub fn heap_limit_pending(&self) -> bool {
        self.heap_limit.is_some_and(|l| l.pending().get())
    }

    /// The collection the heap limit asked for cannot run yet: raw frames are on the stack (compiled code that called JS through a helper,
    /// a nested execute) and nothing can be collected until they return, however long that takes. Until then the limit is watched at twice
    /// its value: a heap that doubles past the limit without a chance to collect is judged as it is (the callback may still raise it),
    /// instead of growing without bound. Garbage made in the meantime gets the other half as room.
    pub fn defer_heap_limit(&self) {
        self.limits().defer(self.mc.gc_scope());
    }

    pub fn recheck_heap_limit(&self) {
        self.limits().recheck(self.mc.gc_scope());
    }

    const SPARE_REGS: usize = 8;

    pub fn after(&self, delay: core::time::Duration, keep_alive: bool) -> Result<(crate::JsObject<'scope>, u64), Error> {
        let Some(timers) = self.timers else { return Err(self.throw(crate::ErrorKind::Type, "timers need a runtime with an event loop (j8::Runtime::run_until_idle)")) };
        let promise = self.new_promise();
        let (resolve, _) = self.promise_resolvers(promise);
        Ok((promise, timers.arm(self.platform.now().saturating_add(delay), keep_alive, self.global(resolve.into()))))
    }

    pub fn cancel_after(&self, id: u64) {
        if let Some(timers) = self.timers {
            timers.cancel(id);
        }
    }

    #[inline]
    fn stack_address() -> usize {
        let marker = 0u8;
        core::hint::black_box(core::ptr::addr_of!(marker)) as usize
    }

    pub(crate) fn stack_limit_here(size: usize) -> usize {
        Self::stack_address().saturating_sub(size)
    }

    /// Whether `size` bytes of the stack are left.
    pub fn has_stack(&self, size: usize) -> bool {
        Self::stack_address().saturating_sub(size) > self.stack_limit
    }

    #[inline]
    pub fn check_stack(&self) -> Result<(), Error> {
        if Self::stack_address() < self.stack_limit {
            return Err(self.throw(crate::ErrorKind::Range, "Maximum call stack size exceeded"));
        }
        Ok(())
    }

    pub fn joining(&mut self) -> &mut Visiting<'scope> {
        &mut self.joining
    }

    pub fn spawn<'i>(&self, job: crate::AsyncJob<'i>) -> Result<(), crate::AsyncJob<'i>> {
        match self.spawned {
            Some(q) => {
                q.push(unsafe { crate::rebrand(job) });
                Ok(())
            }
            None => Err(job),
        }
    }

    pub fn park(&self) -> crate::Error {
        let v = self.take_exception();
        let root = self.global(v);
        crate::Error::Parked(self.parked.borrow_mut().park(root))
    }

    pub fn unpark(&self, ticket: u64) -> crate::Error {
        let v = self.parked.borrow_mut().unpark(ticket).map_or(Value::Undefined, |root| self.local(&root));
        self.mc.raise(v)
    }

    pub fn take_regs(&mut self) -> Vec<Value<'scope>> {
        self.spare_regs.pop().unwrap_or_default()
    }

    pub fn give_regs(&mut self, mut regs: Vec<Value<'scope>>) {
        if self.spare_regs.len() < Self::SPARE_REGS {
            regs.clear();
            self.spare_regs.push(regs);
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn call(&mut self, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.call(self, callee, this, args)
    }

    /// The realm's host object (`Context::host`), made on first use as a plain object with no prototype. Script
    /// cannot reach it; the host passes it to code it trusts (`ScriptKind::Entry`).
    pub fn host_object(&mut self) -> JsObject<'scope> {
        if let Some(o) = *self.context.host.get() {
            return o;
        }
        let o = crate::ObjectData { proto: None, ..crate::ObjectData::default() }.alloc(self.mc);
        self.context.host.set(self.mc, Some(o));
        o
    }

    /// Load and evaluate an ES module synchronously, returning its namespace object.
    pub fn require_module(&mut self, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        let invoke = self.invoke;
        invoke.require_module(self, path, text)
    }

    /// Lets the code `f` calls be collected in, and whether it was: the caller has everything it goes on with among the
    /// handles, and reads it there again when it was. A loop puts its values there once instead of holding them for each call.
    #[inline]
    pub fn safely<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> (R, bool) {
        let before = self.mc.generation();
        self.gc_safe.set(true);
        let r = f(self);
        self.gc_safe.set(false);
        (r, self.mc.generation() != before)
    }

    /// Runs `f`, which calls a script, and gives `kept` back: what it names is alive then, and may have moved.
    pub fn keeping<K: Kept<'scope> + 'scope, R>(&mut self, kept: Box<K>, f: impl FnOnce(&mut Self) -> R) -> (R, Box<K>) {
        let depth = self.kept.len();
        self.kept.push(kept);
        let r = f(self);
        self.kept.truncate(depth + 1);
        let Some(kept) = self.kept.pop() else { unreachable!("pushed above") };
        // SAFETY: it is the box pushed above, as whoever pushes another takes it away again.
        (r, unsafe { Box::from_raw(Box::into_raw(kept).cast::<K>()) })
    }

    pub fn holding<R>(&mut self, held: &mut [Value<'scope>], f: impl FnOnce(&mut Self) -> R) -> (R, bool) {
        let mark = self.handles.len();
        self.handles.extend_from_slice(held);
        let r = self.safely(f);
        held.copy_from_slice(&self.handles[mark..mark + held.len()]);
        self.handles.truncate(mark);
        r
    }

    /// [`Self::call`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn call_safe(&mut self, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        self.gc_safe.set(true);
        let invoke = self.invoke;
        invoke.call(self, callee, this, args)
    }

    pub fn callback(&mut self, callee: Value<'scope>, this: Value<'scope>) -> Callback<'scope> {
        let invoke = self.invoke;
        invoke.callback(self, callee, this)
    }

    /// Whether `v` is a plain function of code that is not strict.
    pub fn is_sloppy_function(&self, v: Value<'scope>) -> bool {
        v.as_object().and_then(|o| o.closure()).is_some_and(|c| self.invoke.is_sloppy_function(&c))
    }

    pub fn is_constructor(&self, v: Value<'scope>) -> bool {
        let Some(o) = v.as_object() else { return false };
        match &o.borrow().kind {
            crate::ObjectKind::Function(c) => self.invoke.constructs(c),
            crate::ObjectKind::Native(n) => n.constructor,
            crate::ObjectKind::NativeClosure(c) => c.constructor,
            crate::ObjectKind::Bound(b) => self.is_constructor(b.target),
            crate::ObjectKind::Proxy(p) => p.constructor,
            _ => false,
        }
    }

    pub fn proto_from_ctor(&mut self, new_target: Value<'scope>, fallback: JsObject<'scope>) -> Result<JsObject<'scope>, Error> {
        if new_target == Value::Undefined {
            return Ok(fallback);
        }
        match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => Ok(p),
            _ => self.function_behind(new_target).map(|()| fallback),
        }
    }

    /// Finds the function `v` stands for, to know its realm; there is none behind a revoked proxy.
    pub fn function_behind(&mut self, v: Value<'scope>) -> Result<(), Error> {
        let mut next = v.as_object();
        while let Some(o) = next {
            next = match self.proxy_parts(o) {
                Some(parts) => Some(parts?.0),
                None => match &o.borrow().kind {
                    crate::ObjectKind::Bound(b) => b.target.as_object(),
                    _ => None,
                },
            };
        }
        Ok(())
    }

    pub fn create_from_ctor(&mut self, new_target: Value<'scope>, fallback: JsObject<'scope>, kind: crate::ObjectKind<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = self.proto_from_ctor(new_target, fallback)?;
        Ok(crate::ObjectData { kind, proto: Some(proto), ..crate::ObjectData::default() }.alloc(self.mc))
    }

    pub fn wrap_primitive(&mut self, new_target: Value<'scope>, v: Value<'scope>, fallback: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if new_target == Value::Undefined {
            return Ok(v);
        }
        Ok(self.create_from_ctor(new_target, fallback, crate::ObjectKind::Primitive(v))?.into())
    }

    /// Has `gate` called before a script of this realm makes code of its own (`HostEnsureCanCompileStrings`,
    /// `HostGetCodeForEval` and `HostEnsureCanCompileWasmBytes`), and what it throws thrown in place of that:
    ///
    /// - `gate("eval", value)`, for `eval(value)` with a string or an object: gives the text that is run, or anything but
    ///   a string when `value` is an object that is not code, which `eval` then gives back (a string without an answer
    ///   in text is an `EvalError`);
    /// - `gate("function", source, ...args)`, for `new Function(...args)` and its like, of which `source` is the whole text;
    /// - `gate("wasm")`, before bytes become a WebAssembly module (`WebAssembly.validate` makes none).
    ///
    /// What the embedder itself has compiled does not pass it.
    pub fn set_code_gate(&mut self, gate: Option<JsObject<'scope>>) {
        self.context.code_gate.set(self.mc, gate);
    }

    /// What the gate makes of `args`, whose first is the kind and second the code; the code itself without one.
    pub fn pass_code_gate(&mut self, kind: &str, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let code = args.first().copied().unwrap_or_default();
        let Some(gate) = *self.context.code_gate.get() else { return Ok(code) };
        let text = |v: Value<'scope>| matches!(v.kind(), crate::ValueKind::String(_));
        let name = Value::String(self.string(kind));
        let given: alloc::vec::Vec<_> = core::iter::once(name).chain(args.iter().copied()).collect();
        let answer = self.call(gate.into(), Value::Undefined, &given)?;
        if kind == "eval" && text(code) && !text(answer) {
            return Err(self.throw(crate::ErrorKind::Eval, "The code gate gave no text to evaluate"));
        }
        Ok(answer)
    }

    pub fn eval_code(&mut self, src: &str, kind: CodeKind) -> Result<Value<'scope>, Error> {
        self.eval_text(src, kind, false)
    }

    pub fn eval_code_safe(&mut self, src: &str, kind: CodeKind) -> Result<Value<'scope>, Error> {
        self.gc_safe.set(true);
        self.eval_text(src, kind, false)
    }

    pub fn eval_text(&mut self, src: &str, kind: CodeKind, hidden: bool) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.eval_code(self, src, kind, hidden)
    }

    pub fn resume(&mut self, coroutine: crate::JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error> {
        let invoke = self.invoke;
        invoke.resume(self, coroutine, mode, value)
    }

    pub fn construct(&mut self, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let invoke = self.invoke;
        invoke.construct(self, callee, args, new_target)
    }

    /// [`Self::construct`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn construct_safe(&mut self, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.gc_safe.set(true);
        self.construct(callee, args, new_target)
    }
}
