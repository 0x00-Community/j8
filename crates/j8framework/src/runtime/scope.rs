use crate::ScopeLocal;
use crate::ValueKind;
use alloc::boxed::Box;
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

    /// Compiles `src` in the running realm, where a syntax error is thrown, and evaluates it in `realm` as an indirect `eval` there: the inner result.
    fn eval_in(&self, agent: &mut Scope<'scope, '_>, realm: ScopeLocal<'scope, Context<'scope>>, src: &str, hidden: bool) -> Result<Result<Value<'scope>, Error>, Error>;

    /// `import(specifier)` of the running function, in the running realm.
    fn import(&self, agent: &mut Scope<'scope, '_>, specifier: Value<'scope>) -> Result<crate::JsObject<'scope>, Error>;

    /// Load and evaluate an ES module synchronously, returning its namespace object (`require(esm)`).
    /// Fails if the graph uses top-level `await` or cannot complete synchronously.
    fn require_module(&self, agent: &mut Scope<'scope, '_>, _path: &str, _text: &str) -> Result<crate::JsObject<'scope>, Error> {
        Err(agent.throw(crate::ErrorKind::Type, "require_module is not supported by this executor"))
    }

    fn constructs(&self, closure: &crate::Closure<'scope>) -> bool;

    /// Whether it is a plain function of code that is not strict.
    fn is_sloppy_function(&self, closure: &crate::Closure<'scope>) -> bool;

    /// The realm the code of `closure` was loaded in.
    fn closure_realm(&self, _closure: &crate::Closure<'scope>) -> u32 {
        crate::NO_REALM
    }

    /// See [`Scope::frame_realm`].
    fn frame_realm(&self, _depth: usize) -> Option<u32> {
        None
    }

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

    /// Collect the heap at once from inside the running native, keeping `held` and updating it in place, when the native was called straight from running
    /// code at a safe point and nothing else on the stack keeps values the collector cannot see. Returns whether it collected.
    fn collect(&self, _agent: &mut Scope<'scope, '_>, _held: &mut [Value<'scope>]) -> bool {
        false
    }

    /// Pay for work of a native worth `units` bytecode instructions.
    fn spend(&self, _a: &Scope<'scope, '_>, _units: usize) {}

    /// What the implementation keeps under `brand`, for the natives that come with it: as `HostObject::find`.
    fn find(&self, _brand: core::any::TypeId) -> Option<core::ptr::NonNull<()>> {
        None
    }
}

pub type CallbackRun = for<'scope, 'x> unsafe fn(&mut Scope<'scope, 'x>, &Callback<'scope>, &[Value<'scope>]) -> Option<Result<Value<'scope>, Error>>;

pub struct Callback<'scope> {
    pub callee: Value<'scope>,
    pub this: Value<'scope>,
    /// Runs it another way than `Invoke::call`, or declines this time.
    pub run: Option<CallbackRun>,
    pub arity: usize,
    pub env: *mut (),
    pub release: Option<unsafe fn(*mut ())>,
    /// Nothing but this callback has run since it last returned.
    pub quiet: core::cell::Cell<bool>,
}

impl<'scope> From<(Value<'scope>, Value<'scope>)> for Callback<'scope> {
    fn from((callee, this): (Value<'scope>, Value<'scope>)) -> Self {
        Self { callee, this, run: None, arity: 0, env: core::ptr::null_mut(), release: None, quiet: core::cell::Cell::new(false) }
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

/// What a native goes on with once the script it calls returns, when a collection may run under it. The collector reads the values and writes back where they
/// are after it, so that they cost nothing while none runs.
pub trait Kept<'scope> {
    /// Calls `f` with each of them, always in the same order.
    fn each(&mut self, f: &mut dyn FnMut(&mut Value<'scope>));
}

/// A function a native calls in a loop, in which can be collected each time: what the native goes on with is in `held`, which is kept right.
/// It can put more among the handles, above them, for as long as the loop runs.
pub struct Repeated<'scope, const N: usize> {
    pub held: [Value<'scope>; N],
    cb: Callback<'scope>,
    at: usize,
    generation: u64,
    quiet: bool,
}

impl<'scope, const N: usize> Repeated<'scope, N> {
    /// Calls it. What runs another script between two calls says so with [`Self::interrupted`].
    #[inline]
    pub fn call(&mut self, a: &mut Scope<'scope, '_>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if a.mc.generation() != self.generation {
            self.renew(a);
        }
        let args = &args[..self.cb.passed().unwrap_or(args.len()).min(args.len())];
        a.handles[self.at..self.at + N].copy_from_slice(&self.held);
        let (r, moved) = a.safely(|a| if self.quiet { self.cb.again(a, args) } else { self.cb.call(a, args) });
        self.quiet = true;
        if moved {
            self.held.copy_from_slice(&a.handles[self.at..self.at + N]);
            self.renew(a);
        }
        r
    }

    /// Another script has run since the last call.
    #[inline]
    pub fn interrupted(&mut self) {
        self.quiet = false;
    }

    /// One step of the iterator held at `at` with its `next` after it.
    pub fn step(&mut self, a: &mut Scope<'scope, '_>, at: usize) -> Result<Option<Value<'scope>>, Error> {
        self.quiet = false;
        a.iterator_step_held(&mut self.held, at)
    }

    #[cold]
    #[inline(never)]
    fn renew(&mut self, a: &mut Scope<'scope, '_>) {
        self.cb = a.callback(a.handles[self.at + N], a.handles[self.at + N + 1]);
        self.generation = a.mc.generation();
        self.quiet = false;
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
    pub(crate) addresses: &'x alloc::sync::Arc<crate::backing::AddressRoom>,
    pub(crate) heap_limit: Option<&'x crate::HeapLimit<'x>>,
    pub(crate) stack_limit: usize,
    pub(crate) allow_atomics_wait: bool,
    pub(crate) joining: Visiting<'scope>,
    pub gc_safe: core::cell::Cell<bool>,
    pub handles: Vec<Value<'scope>>,
    /// What natives go on with that are in [`Scope::with_kept`], the innermost last.
    pub kept: Vec<Box<dyn Kept<'scope> + 'scope>>,
    pub(crate) realms: &'x crate::Realms<'x>,
    /// Whether there are several, so that code that runs in the only one need not look which it is.
    pub(crate) several_realms: bool,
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

    /// The objects being visited, which a collection moves.
    pub fn entries(&mut self) -> &mut [JsObject<'scope>] {
        &mut self.0
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn can_block(&self) -> bool {
        self.allow_atomics_wait
    }

    /// Pays for work of a native worth `units` bytecode instructions, before doing it: fails when the isolate is terminating.
    pub fn work(&self, units: usize) -> Result<(), Error> {
        self.invoke.spend(self, units);
        self.check_stop()
    }

    /// Fails when the isolate is terminating: for the steps of work that was paid for as a whole.
    #[inline]
    pub fn check_stop(&self) -> Result<(), Error> {
        if self.stop.observe() { Err(Error::Terminated) } else { Ok(()) }
    }

    /// As [`Scope::work`] for going once over `bytes` of text or numbers.
    pub fn work_on(&self, bytes: usize) -> Result<(), Error> {
        self.work(bytes / Self::BYTES_PER_UNIT)
    }

    const BYTES_PER_UNIT: usize = 16;

    /// Throws what a compilation or a load failed with, where a script can catch it.
    pub fn raise(&self, e: Error) -> Error {
        match e {
            Error::Syntax(m) => self.throw(crate::ErrorKind::Syntax, &m),
            Error::Range(m) => self.throw(crate::ErrorKind::Range, &m),
            e => e,
        }
    }

    /// As [`crate::Isolate::heap_used`].
    pub fn heap_used(&self) -> usize {
        self.mc.gc_scope().effective()
    }

    /// As [`crate::Isolate::su_current`].
    pub fn su_current(&self) -> paragc::SuUsage {
        self.mc.gc_scope().su_current()
    }

    /// How many bytes the heap may take now, when that is limited.
    pub fn heap_limit(&self) -> Option<usize> {
        self.heap_limit.map(crate::HeapLimit::current)
    }

    pub fn check_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        let gc = self.mc.gc_scope();
        let bound = limit.bound(gc.external());
        if gc.effective() > bound {
            limit.pending().set(true);
            self.stop.request_collect();
        } else {
            crate::HeapLimit::arm(gc, bound);
        }
    }

    /// Count `bytes` that an object is about to own outside the heap (a buffer's bytes) in the heap's use, or refuse them with a RangeError when they would take
    /// the heap past its limit (see [`crate::Isolate::set_heap_limit`]). Ask before taking the memory, and keep the charge with it: dropping the charge gives
    /// the bytes back. Under a limit, once the garbage made since the last collection could fill the room left, the limit asks for a full collection at the
    /// next safe point, so that the next buffer is judged on what is live rather than on garbage.
    pub fn charge_external(&self, bytes: usize) -> Result<crate::ExternalCharge, Error> {
        self.try_charge_external(bytes).ok_or_else(|| self.throw(crate::ErrorKind::Range, "Array buffer allocation failed"))
    }

    /// As [`Scope::charge_external`], refusing with None (and no exception), for an operation that reports failure itself (a WebAssembly memory's grow).
    pub fn try_charge_external(&self, bytes: usize) -> Option<crate::ExternalCharge> {
        self.charge_or_refuse(bytes, true)
    }

    /// A shared memory made here. None when there is no room for it: one that may grow takes addresses for all it may have, and an isolate's memories get so
    /// many together. No other count shows those, so the heap is collected soon once half of them are taken.
    pub fn shared_memory(&self, len: usize, max: Option<usize>) -> Option<alloc::sync::Arc<crate::SharedMemory>> {
        let memory = crate::SharedMemory::made(len, max, Some(self.addresses));
        if self.addresses.is_crowded() {
            self.stop.request_full_collect();
        }
        memory
    }

    /// As [`Scope::charge_external`], for a native called straight from running code whose only live values are `held`: when the bytes are refused, the
    /// heap is collected at once, keeping `held` (updated in place, as objects move), and they are asked for again, so that buffers dropped since the last
    /// collection do not make this one fail. Every other value the caller kept is stale once this returns. Where no collection can run (the native was
    /// called by other Rust code, or compiled code is on the stack) it refuses as [`Scope::charge_external`] does.
    pub fn charge_external_holding(&mut self, bytes: usize, held: &mut [Value<'scope>]) -> Result<crate::ExternalCharge, Error> {
        self.try_charge_external_holding(bytes, held).ok_or_else(|| self.throw(crate::ErrorKind::Range, "Array buffer allocation failed"))
    }

    /// As [`Scope::charge_external_holding`], refusing with None (and no exception).
    pub fn try_charge_external_holding(&mut self, bytes: usize, held: &mut [Value<'scope>]) -> Option<crate::ExternalCharge> {
        if let Some(charge) = self.try_charge_external(bytes) {
            return Some(charge);
        }
        let invoke = self.invoke;
        if invoke.collect(self, held) { self.charge_or_refuse(bytes, false) } else { None }
    }

    fn charge_or_refuse(&self, bytes: usize, collect_if_refused: bool) -> Option<crate::ExternalCharge> {
        let gc = self.mc.gc_scope();
        let Some(limit) = self.heap_limit else { return Some(gc.charge_external(bytes)) };
        let external = gc.external();
        if !limit.admits(gc.effective(), external, bytes) {
            if collect_if_refused {
                limit.pending().set(true);
                self.stop.request_collect();
            }
            return None;
        }
        let bound = limit.bound(external.saturating_add(bytes));
        if !limit.pending().get() {
            crate::HeapLimit::arm(gc, bound);
        }
        let charge = gc.charge_external(bytes);
        if limit.is_short(gc.effective(), gc.external()) {
            limit.pending().set(true);
            self.stop.request_collect();
        }
        Some(charge)
    }

    /// Whether an object of `bytes` fits where nothing can be collected (a WebAssembly array): not when the heap would go past twice its limit with it, where
    /// [`Scope::defer_heap_limit`] stops what grows it in small steps.
    pub fn has_heap_room(&self, bytes: usize) -> bool {
        let gc = self.mc.gc_scope();
        self.heap_limit.is_none_or(|limit| gc.effective().saturating_add(bytes) <= limit.bound(gc.external()).saturating_add(limit.current()))
    }

    pub fn heap_limit_pending(&self) -> bool {
        self.heap_limit.is_some_and(|l| l.pending().get())
    }

    /// After a collection at a safe point, give back the buffer room that what buffers still hold leaves mostly unused, or, when another isolate asked
    /// for the collection (`short`), all room past what they hold, so that isolates drawing on the same budget can have it while this one runs on.
    pub fn settle_heap_room(&self, short: bool) {
        if let Some(limit) = self.heap_limit {
            let gc = self.mc.gc_scope();
            limit.collected(gc.effective());
            limit.settle(gc.external(), short);
        }
    }

    /// The collection the heap limit asked for cannot run yet: raw frames are on the stack (compiled code that called JS through a helper,
    /// a nested execute) and nothing can be collected until they return, however long that takes. Until then the objects' limit is watched at
    /// twice its value: a heap whose objects double past the limit without a chance to collect is judged as it is (the callback may still raise
    /// it), instead of growing without bound. Garbage made in the meantime gets the other half as room.
    pub fn defer_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        if !limit.pending().get() {
            return;
        }
        let gc = self.mc.gc_scope();
        let doubled = limit.bound(gc.external()).saturating_add(limit.current());
        if gc.effective() > doubled {
            self.recheck_heap_limit();
        } else {
            crate::HeapLimit::arm(gc, doubled);
        }
    }

    pub fn recheck_heap_limit(&self) {
        let Some(limit) = self.heap_limit else { return };
        if !limit.pending().replace(false) {
            return;
        }
        let gc = self.mc.gc_scope();
        let external = gc.external();
        if limit.exceeded(gc.effective(), external) {
            limit.stopped().set(true);
            self.stop.request();
        } else {
            crate::HeapLimit::arm(gc, limit.bound(external));
        }
    }

    const SPARE_REGS: usize = 8;

    /// Settle a promise after `delay`, and the id to give up on it with ([`Self::cancel_after`]). With `keep_alive` the
    /// event loop is not idle before it fires or is cancelled.
    pub fn after(&self, delay: core::time::Duration, keep_alive: bool) -> Result<(crate::JsObject<'scope>, u64), Error> {
        let Some(timers) = self.timers else { return Err(self.throw(crate::ErrorKind::Type, "timers need a runtime with an event loop (j8::Runtime::run_until_idle)")) };
        let promise = self.new_promise();
        let (resolve, _) = self.promise_resolvers(promise);
        Ok((promise, timers.arm(self.platform.now().saturating_add(delay), keep_alive, self.global(resolve.into()))))
    }

    /// Drop a timer [`Self::after`] set that has not fired: its promise stays pending and the event loop no longer waits
    /// for it. An id that has fired, or was cancelled, is nothing.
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

    /// Below this address of the native stack [`Self::check_stack`] throws.
    pub fn stack_limit(&self) -> usize {
        self.stack_limit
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

    pub fn spawn<'i>(&self, mut job: crate::AsyncJob<'i>) -> Result<(), crate::AsyncJob<'i>> {
        job.realm = self.realm();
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

    pub fn holding<R>(&mut self, held: &mut [Value<'scope>], f: impl FnOnce(&mut Self) -> R) -> (R, bool) {
        let mark = self.handles.len();
        self.handles.extend_from_slice(held);
        let r = self.safely(f);
        held.copy_from_slice(&self.handles[mark..mark + held.len()]);
        self.handles.truncate(mark);
        r
    }

    /// Keeps `held` right over `f`, for what itself says where it can be collected in: the `_safe` operations.
    pub fn keeping<R>(&mut self, held: &mut [Value<'scope>], f: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.handles.len();
        self.handles.extend_from_slice(held);
        let r = f(self);
        held.copy_from_slice(&self.handles[mark..mark + held.len()]);
        self.handles.truncate(mark);
        r
    }

    /// Runs the loop `f` of a native, which calls `callee` with `this` again and again and goes on with `held`: see [`Repeated`].
    pub fn repeating<const N: usize, R>(&mut self, held: [Value<'scope>; N], callee: Value<'scope>, this: Value<'scope>, f: impl FnOnce(&mut Self, &mut Repeated<'scope, N>) -> R) -> R {
        let at = self.handles.len();
        self.handles.extend_from_slice(&held);
        self.handles.extend([callee, this]);
        let cb = self.callback(callee, this);
        let generation = self.mc.generation();
        let r = f(self, &mut Repeated { held, cb, at, generation, quiet: false });
        self.handles.truncate(at);
        r
    }

    /// Runs `f`, which calls a script, and gives `kept` back: what it names is alive then, and may have moved.
    pub fn with_kept<K: Kept<'scope> + 'scope, R>(&mut self, kept: Box<K>, f: impl FnOnce(&mut Self) -> R) -> (R, Box<K>) {
        let depth = self.kept.len();
        self.kept.push(kept);
        let r = f(self);
        self.kept.truncate(depth + 1);
        let Some(kept) = self.kept.pop() else { unreachable!("pushed above") };
        // SAFETY: it is the box pushed above, as whoever pushes another takes it away again.
        (r, unsafe { Box::from_raw(Box::into_raw(kept).cast::<K>()) })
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
        v.as_object().is_some_and(|o| o.closure().is_some_and(|c| self.invoke.is_sloppy_function(&c)))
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

    /// `GetPrototypeFromConstructor` (ECMA-262 §10.1.14): `new_target.prototype` or, when that is no object, the `fallback` of `new_target`'s realm.
    pub fn proto_from_ctor(&mut self, new_target: Value<'scope>, fallback: impl FnOnce(&Context<'scope>) -> JsObject<'scope>) -> Result<JsObject<'scope>, Error> {
        let Some(ctor) = new_target.as_object() else { return Ok(fallback(&self.context)) };
        match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => Ok(p),
            _ => {
                let realm = self.function_realm(ctor)?;
                Ok(fallback(&self.realm_or_running(realm)))
            }
        }
    }

    pub fn create_from_ctor(&mut self, new_target: Value<'scope>, fallback: impl FnOnce(&Context<'scope>) -> JsObject<'scope>, kind: crate::ObjectKind<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = self.proto_from_ctor(new_target, fallback)?;
        Ok(crate::ObjectData { kind, proto: Some(proto), ..crate::ObjectData::default() }.alloc(self.mc))
    }

    pub fn wrap_primitive(&mut self, new_target: Value<'scope>, v: Value<'scope>, fallback: impl FnOnce(&Context<'scope>) -> JsObject<'scope>) -> Result<Value<'scope>, Error> {
        if new_target == Value::Undefined {
            return Ok(v);
        }
        Ok(self.create_from_ctor(new_target, fallback, crate::ObjectKind::Primitive(v))?.into())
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

    /// See [`Invoke::eval_in`].
    pub fn eval_in(&mut self, realm: ScopeLocal<'scope, Context<'scope>>, src: &str, hidden: bool) -> Result<Result<Value<'scope>, Error>, Error> {
        let invoke = self.invoke;
        invoke.eval_in(self, realm, src, hidden)
    }

    /// See [`Invoke::import`].
    pub fn import(&mut self, specifier: Value<'scope>) -> Result<crate::JsObject<'scope>, Error> {
        let invoke = self.invoke;
        invoke.import(self, specifier)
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
