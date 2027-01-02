use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ptr::NonNull;

use j8executor::{DeoptFrame, Entry, Executor};
use j8framework::{Error, ObjectData, Scope, Slot as PropSlot, Value, ValueBits};

use jellygas::{Context, Frame, Language, Rep, Slot};

use crate::js::{Exit, Jit};
use crate::js_nodes::{Element, Helper, HelperCall, Js, Made, Store};
use crate::js_source::{NATIVE_ARGS, REGISTER_ARGS};
use crate::shared::{ARGS_WORDS, INT_TAG, OBJECT_TAG, Reason, Record, Shared};
use crate::sysv::sysv;

/// The bytecode instructions machine code runs before it asks the runtime again.
pub const BUDGET_CHUNK: i64 = 8192;

/// The native stack what machine code calls has for itself.
pub(crate) const STACK_MARGIN: u64 = 64 << 10;

/// The native stack there has to be for machine code to be entered.
pub(crate) const STACK_ROOM: u64 = 256 << 10;

/// The native code of a function: the context, the callee, its receiver and three arguments.
pub type NativeFn = sysv!(unsafe fn(*mut Ctx, u64, u64, u64, u64, u64) -> u64);

#[repr(C)]
pub struct Ctx {
    /// What machine code reads and writes, at the offsets it names.
    pub engine: Context<Shared>,
    pub entry: *mut core::ffi::c_void,
    pub exe: *const core::ffi::c_void,
    pub scope: *mut core::ffi::c_void,
    pub jit: *const Jit,
    pub error: Option<Error>,
    /// Machine code the interpreter entered has handed its frames back to it, so that it goes on there instead of taking what the code returned.
    pub resumed: bool,
    /// What the machine code that waited for a call goes on with, as the heap was collected during it: the frames of each piece of it, innermost last. Each
    /// leaves in turn and takes its own.
    collected: Vec<Vec<DeoptFrame<'static>>>,
    /// The frames of machine code that a native calls and that leaves for a collection, innermost piece first: see [`Self::handed_over`].
    over: Vec<Vec<DeoptFrame<'static>>>,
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
        let used = self.granted - self.engine.budget;
        exe.owe(usize::try_from(used).unwrap_or(0));
        self.used += used;
        self.granted = self.engine.budget;
    }

    /// The steps machine code took since it was entered, once they are settled.
    pub fn steps(&self) -> u64 {
        u64::try_from(self.used).unwrap_or(0)
    }

    fn grant(&mut self) {
        self.engine.budget = BUDGET_CHUNK;
        self.granted = BUDGET_CHUNK;
    }

    /// Has the next poll ask the runtime; what was used stays noted.
    fn poll_soon(&mut self) {
        self.granted -= self.engine.budget;
        self.engine.budget = 0;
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
            c.held = 0;
            c.collected.clear();
            c.over.clear();
            c.refresh_ptrs(a);
            c.epoch = jit.bump();
            c.miss = 0;
            c.stack_floor = Jit::stack_floor(a);
            c.entry = core::ptr::null_mut();
            c.exe = exe;
            c.scope = agent;
            c.error = None;
            c.resumed = false;
            c.outermost = 0;
            return c;
        }
        let mut c = Box::new(Ctx {
            engine: Context::with(
                BUDGET_CHUNK,
                Shared {
                    pending: 0,
                    global: 0,
                    script_scope: 0,
                    object_proto: 0,
                    epoch: jit.bump(),
                    miss: 0,
                    stack_floor: Jit::stack_floor(a),
                    held: 0,
                    string_proto: 0,
                    chars: 0,
                    empty: 0,
                    args: [0; ARGS_WORDS],
                },
            ),
            entry: core::ptr::null_mut(),
            exe,
            scope: agent,
            jit,
            error: None,
            resumed: false,
            collected: Vec::new(),
            over: Vec::new(),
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
        self.held = 0;
        self.grant();
        self.pending = 0;
        self.miss = 0;
    }

    /// Has the next native function to be entered noted as the outermost one: no frame is above this floor, so its
    /// stack check asks `j8_enter`.
    pub fn expect_outermost(&mut self) {
        self.stack_floor = u64::MAX;
    }

    /// Runs the native code at `code` of a function with so many parameters, and with the arguments that `arg` gives.
    pub unsafe fn run(&mut self, code: usize, callee: u64, this: u64, arg: impl Fn(usize) -> u64, params: usize) -> u64 {
        for i in REGISTER_ARGS..params {
            self.args[2 + i] = arg(i);
        }
        let f = unsafe { core::mem::transmute::<usize, NativeFn>(code) };
        unsafe { f(self, callee, this, arg(0), arg(1), arg(2)) }
    }

    pub fn refresh_ptrs(&mut self, a: &Scope<'_, '_>) {
        let addr = |o: j8framework::JsObject| Value::Object(o).bits() & ValueBits::PAYLOAD;
        self.global = addr(a.context.global);
        self.script_scope = addr(a.context.script_scope);
        self.object_proto = addr(a.context.object_proto);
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

    /// What the machine code that waits has written down, innermost first ([`Record`]).
    fn records(&self) -> impl Iterator<Item = *const u64> {
        let record = |at: u64| (at != 0).then_some(at as usize as *const u64);
        // SAFETY: what machine code wrote down is on its stack until the call it waits for is over
        core::iter::successors(record(self.held), move |r| record(unsafe { r.byte_offset(Record::OUTER as isize).read() }))
    }

    /// The numbers of the places it waits at.
    pub fn places(&self) -> impl Iterator<Item = u64> {
        // SAFETY: as in `records`
        self.records().map(|r| unsafe { r.byte_offset(Record::PLACE as isize).read() })
    }

    /// Whether all the machine code that waits has written down what its frames hold, as far as the innermost `most` pieces tell.
    pub fn knows(&self, most: usize) -> bool {
        self.places().take(most).all(|place| place & Record::KNOWN != 0)
    }

    /// The frames that the machine code wrote down, innermost last.
    pub fn written<'scope>(&self, jit: &Jit, a: &mut Scope<'scope, '_>) -> Vec<Vec<DeoptFrame<'scope>>> {
        let mut pieces: Vec<_> = self
            .records()
            .map(|r| {
                // SAFETY: as in `records`; the values are behind the number of the place
                let word = |at: isize| unsafe { r.byte_offset(at).read() };
                let exit = jit.written(word(Record::PLACE as isize), |i| word(Record::VALUES as isize + 8 * i.cast_signed()));
                frames(a, &exit)
            })
            .collect();
        pieces.reverse();
        pieces
    }

    /// Runs `f`, a call that machine code waits for. When that `waits`, all its frames are written down, and the heap may be collected.
    fn wait<'scope, 'x, R>(&mut self, a: &mut Scope<'scope, 'x>, waits: bool, f: impl FnOnce(&mut Scope<'scope, 'x>, bool) -> R) -> R {
        /// To look further for each call would take long in a deep recursion; the executor does when it is about to collect.
        const LOOK: usize = 64;
        if !(waits && (!self.collected.is_empty() || self.knows(LOOK))) {
            return f(a, false);
        }
        let exe = unsafe { self.parts() }.0;
        let context = NonNull::from(&mut *self).cast();
        // SAFETY: the values are this scope's, and nothing but the machine code of this context, which runs in it, takes them
        let collected = unsafe { &mut *(&raw mut self.collected).cast::<Vec<Vec<DeoptFrame<'scope>>>>() };
        let r = exe.jit_waits(a, context, collected, |a| f(a, true));
        if self.collected.is_empty() && exe.jit_stands_by() && self.knows(usize::MAX) {
            // A debugger began to wait for something meanwhile: it leaves as for a collection
            // SAFETY: as above
            self.collected = unsafe { core::mem::transmute::<Vec<Vec<DeoptFrame<'scope>>>, Vec<Vec<DeoptFrame<'static>>>>(self.written(self.jit(), a)) };
        }
        if !self.collected.is_empty() {
            self.refresh_ptrs(a);
        }
        r
    }

    /// The frames, outermost first, that the interpreter goes on with for the native that called the machine code, when that left for a collection.
    pub fn handed_over<'scope>(&mut self) -> Option<Vec<DeoptFrame<'scope>>> {
        if self.over.is_empty() {
            return None;
        }
        self.pending = 0;
        // SAFETY: as in `wait`: the native's scope is the one they were made in, and nothing ran since
        let mut pieces = unsafe { core::mem::transmute::<Vec<Vec<DeoptFrame<'static>>>, Vec<Vec<DeoptFrame<'scope>>>>(core::mem::take(&mut self.over)) };
        for caller in pieces.iter_mut().skip(1).filter_map(|frames| frames.last_mut()) {
            // Its call is made, as that of a frame whose callee was inlined
            caller.pc += 1;
        }
        Some(pieces.into_iter().rev().flatten().collect())
    }

    /// Gives machine code what its call gave, or has it leave.
    fn give(&mut self, r: Result<Option<Value<'_>>, Error>) -> u64 {
        match r {
            Ok(Some(v)) => {
                let exe = unsafe { self.parts() }.0;
                let Some(at) = self.collected.last_mut().and_then(|frames| frames.last_mut()) else { return v.bits() };
                // SAFETY: as in `wait`
                at.returned(exe.jit_function(at.func), unsafe { val(v.bits()) });
                self.pending = 1;
                0
            }
            Ok(None) => self.handed(),
            Err(err) => self.fail(err),
        }
    }

    /// Calls `f` for machine code, which `waits`: see [`Self::wait`].
    fn call<'a>(&mut self, f: Value<'a>, this: Value<'a>, args: &[Value<'a>], waits: bool) -> u64 {
        let (exe, a) = unsafe { self.parts() };
        if !a.is_callable(f) {
            return self.fail(exe.jit_not_called(a, f, false));
        }
        let entry = (!self.entry.is_null()).then(|| unsafe { self.entry() });
        let r = self.wait(a, waits, |a, safe| match entry {
            Some(e) => e.call(f, this, args, safe),
            None if safe => a.call_safe(f, this, args).map(Some),
            None => a.call(f, this, args).map(Some),
        });
        if a.stop.is_set() || exe.owes_much() {
            // As after a helper: the call may have asked for a collection that its own frames could not serve, so poll at the next back edge
            self.poll_soon();
        }
        self.epoch = self.jit().bump();
        self.give(r)
    }
}

impl core::ops::Deref for Ctx {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.engine.own
    }
}

impl core::ops::DerefMut for Ctx {
    fn deref_mut(&mut self) -> &mut Shared {
        &mut self.engine.own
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
unsafe fn value<'scope>(rep: Rep, bits: u64) -> Value<'scope> {
    let v = match rep {
        Rep::I32 => Value::Number(f64::from(bits as i64 as i32)),
        Rep::F64 => Value::Number(f64::from_bits(bits)),
        Rep::Bool => Value::Bool(bits & 1 != 0),
        Rep::I64 => unsafe { val(bits | OBJECT_TAG) },
        Rep::Word | Rep::None => unsafe { passed(bits) },
        Rep::F32 => unreachable!("a number only WebAssembly has"),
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
        let HelperCall { helper: Helper::Alloc(shape), operands: n, .. } = jit.call(id) else { unreachable!("machine code calls it to make an object") };
        let (exe, s) = unsafe { ctx.parts() };
        let few = [a, b, c, d];
        let ops = if n > few.len() { &ctx.args[..n] } else { &few[..n] };
        let proto = unsafe { val(ops[0] | OBJECT_TAG) }.as_object();
        let shape = shape.map(|s| unsafe { s.handle() });
        let o = ObjectData::ordinary(s.mc, proto, shape.map_or(0, |s| s.len()));
        if let Some(shape) = shape {
            // Machine code stores the properties it could not pass
            let given = ops[1..].iter().map(|&w| unsafe { passed(w) });
            o.fill(s.mc, shape, given.chain(core::iter::repeat(Value::Undefined)).map(PropSlot::Data));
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
/// no code yet, it is no function, or a primitive receiver is to be wrapped. Arguments behind those in registers are in the context then.
#[inline]
fn compiled(ctx: &mut Ctx, n: usize, [a, b, c, d]: [u64; 4]) -> Option<(usize, [u64; 5])> {
    let in_context = n > 4;
    // First, as a host's function goes no further
    let callee = if in_context { ctx.args[0] } else { a };
    let target = ctx.jit().native_code(unsafe { passed(callee) }.as_object()?.closure()?.func)?;
    if target.has_more {
        ctx.args[n.max(2 + REGISTER_ARGS)..].fill(ValueBits::UNDEFINED);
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

/// Calls what the first word is: in its machine code when it has some for that, or else in the interpreter. From five words on, they are in the context.
fn call(at: *mut Ctx, n: usize, [a, b, c, d]: [u64; 4], waits: bool) -> u64 {
    let ctx = unsafe { &mut *at };
    if let Some((code, [callee, this, a0, a1, a2])) = compiled(ctx, n, [a, b, c, d]) {
        // As `Op::CallJit` does it: the callee charges what it runs, and says in the context when it throws
        let held = ctx.held;
        let v = unsafe { passed(core::mem::transmute::<usize, NativeFn>(code)(at, callee, this, a0, a1, a2)) }.bits();
        unsafe { &mut *at }.held = held;
        return v;
    }
    ctx.jit().reach(ctx.epoch);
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
    ctx.call(values[0], values[1], &values[2..], waits)
}

fn dispatch(ctx: *mut Ctx, id: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    let at = ctx;
    let ctx = unsafe { &mut *at };
    let jit = ctx.jit();
    let HelperCall { helper: h, operands: n, waits } = jit.call(id);
    if matches!(h, Helper::CallSpread) {
        jit.reach(ctx.epoch);
        let words: Vec<u64> = if n > 4 { ctx.args[..n].to_vec() } else { [a, b, c, d][..n].to_vec() };
        let (&last, given) = words.split_last().expect("what is spread");
        let (exe, a) = unsafe { ctx.parts() };
        let last = unsafe { passed(last) };
        let plain = if last.is_nullish() { Err(exe.not_spread(a, last)) } else { a.elements_of(last) };
        let mut values: Vec<Value<'_>> = given.iter().map(|&w| unsafe { passed(w) }).collect();
        let scripted = matches!(plain, Ok(None));
        let more = match plain {
            Ok(Some(more)) => Ok(more),
            Ok(None) => ctx.wait(a, waits, |a, safe| a.keeping(&mut values, |a| a.spread(last, safe))),
            Err(err) => Err(err),
        };
        let more = match more {
            Ok(more) => more,
            Err(err) => return ctx.fail(err),
        };
        let n = given.len() + more.len();
        if scripted || n > ARGS_WORDS {
            // What ran for it may have been collected in
            values.extend(more);
            return ctx.call(values[0], values[1], &values[2..], waits);
        }
        ctx.args[..given.len()].copy_from_slice(given);
        ctx.args[given.len()..n].iter_mut().zip(more).for_each(|(to, v)| *to = v.bits());
        let [a, b, c, d] = core::array::from_fn(|i| if i < n { ctx.args[i] } else { ValueBits::UNDEFINED });
        return call(at, n, [a, b, c, d], waits);
    }
    if matches!(h, Helper::Call) {
        return call(at, n, [a, b, c, d], waits);
    }
    jit.reach(ctx.epoch);
    if matches!(h, Helper::Rest) {
        // Only code that was entered with the frame asks
        let rest = unsafe { ctx.entry() }.rest();
        return Value::Object(unsafe { ctx.parts() }.1.array(rest)).bits();
    }
    let mut buf = [0u64; ARGS_WORDS];
    if n > 4 {
        buf[..n].copy_from_slice(&ctx.args[..n]);
    } else {
        buf[..4].copy_from_slice(&[a, b, c, d]);
    }
    let ops = &buf[..n.min(ARGS_WORDS)];
    let (exe, a) = unsafe { ctx.parts() };
    let mut keep = false;
    let r = match h {
        Helper::Fast(index, out) => {
            let Some(v) = fast(a, index, ops) else {
                ctx.miss = 1;
                return 0;
            };
            keep = true;
            Ok(pack(out, v))
        }
        Helper::InlinePush(index) => {
            let given = fast(a, index, ops);
            keep = given.is_some();
            given.map_or_else(|| native(ctx, a, j8framework::FastOut::Number, ops, waits), |v| Ok(pack(j8framework::FastOut::Number, v)))
        }
        Helper::Direct(_, out) => {
            ctx.miss = 0;
            native(ctx, a, out, ops, waits)
        }
        Helper::Construct => {
            // SAFETY: what it takes are values: a value is its word
            let v = unsafe { core::slice::from_raw_parts(ops.as_ptr().cast::<Value<'_>>(), ops.len()) };
            if !a.is_constructor(v[0]) {
                return ctx.fail(exe.jit_not_called(a, v[0], true));
            }
            ctx.wait(a, waits, |a, safe| if safe { a.construct_safe(v[0], &v[2..], v[1]) } else { a.construct(v[0], &v[2..], v[1]) }).map(Value::bits)
        }
        _ => helper(jit, exe, a, h, ops, ctx.epoch, &mut keep),
    };
    if a.stop.is_set() || exe.owes_much() {
        // As in the interpreter: what the helper allocated may have asked for a collection or crossed the heap
        // limit, and the next poll serves that instead of the poll after up to BUDGET_CHUNK more instructions
        ctx.poll_soon();
    }
    if !keep
        && !matches!(
            h,
            Helper::ModF
                | Helper::ToBoolean
                | Helper::CreateClosure(..)
                | Helper::CreateContext(..)
                | Helper::ObjectLiteral(..)
                | Helper::Constant(..)
                | Helper::GlobalProbe(_)
                | Helper::PeekNamed(..)
        )
    {
        ctx.epoch = jit.bump();
    }
    if let Helper::GlobalProbe(_) | Helper::PeekNamed(..) = h {
        ctx.miss = u64::from(matches!(r, Ok(MISS)));
    }
    match (r, h) {
        (Ok(w), Helper::Direct(_, out)) if !ctx.collected.is_empty() => ctx.give(Ok(Some(unpack(out, w)))),
        (Ok(w), _) if !ctx.collected.is_empty() => ctx.give(Ok(Some(unsafe { val(w) }))),
        (Ok(w), _) => w,
        (Err(err), _) => ctx.fail(err),
    }
}

const MISS: u64 = u64::MAX;

fn pack(out: j8framework::FastOut, v: Value<'_>) -> u64 {
    match out {
        j8framework::FastOut::Number => v.as_number().unwrap_or(f64::NAN).to_bits(),
        j8framework::FastOut::Bool => u64::from(v.bits() == ValueBits::TRUE),
        j8framework::FastOut::Value => v.bits(),
    }
}

/// The value that `pack` made `w` of.
fn unpack<'scope>(out: j8framework::FastOut, w: u64) -> Value<'scope> {
    match out {
        j8framework::FastOut::Number => Value::Number(f64::from_bits(w)),
        j8framework::FastOut::Bool => Value::Bool(w != 0),
        j8framework::FastOut::Value => unsafe { val(w) },
    }
}

/// What the built-in of `index`, which the first of `ops` has to be, gives by its fast entry.
fn fast<'scope>(a: &mut Scope<'scope, '_>, index: u32, ops: &[u64]) -> Option<Value<'scope>> {
    let v = |i: usize| unsafe { val::<'scope>(ops.get(i).copied().unwrap_or(ValueBits::UNDEFINED)) };
    let callee = v(0).as_object().and_then(|o| o.native())?;
    let entry = a.context.fast_builtins.get().get(usize::try_from(index).unwrap_or(usize::MAX))?;
    if !core::ptr::fn_addr_eq(callee.f, entry.native) {
        return None;
    }
    match entry.call {
        j8framework::FastCall::A0(f) if ops.len() == 2 => f(a, v(1)),
        j8framework::FastCall::A1(f) if ops.len() == 3 => f(a, v(1), v(2)),
        j8framework::FastCall::A2(f) if ops.len() == 4 => f(a, v(1), v(2), v(3)),
        _ => None,
    }
}

/// Calls the built-in that the first of `ops` is.
fn native<'scope>(ctx: &mut Ctx, a: &mut Scope<'scope, '_>, out: j8framework::FastOut, ops: &[u64], waits: bool) -> Result<u64, Error> {
    // SAFETY: what it takes are values: a value is its word
    let v = unsafe { core::slice::from_raw_parts(ops.as_ptr().cast::<Value<'scope>>(), ops.len()) };
    let value = ctx.wait(a, waits, |a, safe| if safe { a.call_safe(v[0], v[1], &v[2..]) } else { a.call(v[0], v[1], &v[2..]) })?;
    Ok(pack(out, value))
}

fn helper<'scope>(jit: &Jit, exe: &Executor, a: &mut Scope<'scope, '_>, h: Helper, ops: &[u64], epoch: u64, keep: &mut bool) -> Result<u64, Error> {
    let v = |i: usize| unsafe { val::<'scope>(ops.get(i).copied().unwrap_or(ValueBits::UNDEFINED)) };
    Ok(match h {
        Helper::Call | Helper::CallSpread | Helper::Rest | Helper::Construct | Helper::Direct(..) | Helper::Fast(..) | Helper::InlinePush(_) => unreachable!("`dispatch` has the context they need"),
        Helper::PeekNamed(f, k, pc) => exe.jit_function(f).peek_named(a, pc as usize, v(0), k as usize).map_or(MISS, Value::bits),
        Helper::GetNamed(f, k, pc) => exe.jit_named_load(a, f, pc as usize, v(0), k as usize)?.bits(),
        Helper::SetNamed(f, k, pc, store) => {
            let f = exe.jit_function(f);
            match (store, v(0).as_object()) {
                (Store::Define, Some(o)) => f.define_named(a, pc as usize, o, k as usize, v(1))?,
                _ => f.set_named(a, pc as usize, v(0), k as usize, v(1), store != Store::Sloppy)?,
            }
            0
        }
        Helper::GetPrivate(f, pc) => exe.jit_function(f).get_private(a, pc as usize, v(0), v(1))?.bits(),
        Helper::HasPrivate(f, pc) => exe.jit_function(f).has_private(a, pc as usize, v(0), v(1))?.into(),
        Helper::SetPrivate(f, pc, define) => {
            exe.jit_function(f).store_private(a, pc as usize, [v(0), v(1), v(2)], define)?;
            0
        }
        Helper::CreateClosure(f, k) => Value::Object(exe.jit_create_closure(a, f, k as usize, v(0).as_context())).bits(),
        Helper::CreateContext(shape, n) => Value::context(j8framework::Env::context(n as usize, Value::Undefined, v(0).as_context(), Some(shape), None).alloc(a.mc)).bits(),
        Helper::ObjectLiteral(f, k) => Value::Object(exe.jit_object_literal(a, f, k as usize)).bits(),
        Helper::RegExpLiteral(f, pat, bits) => exe.jit_regexp_literal(a, f, pat as usize, u16::try_from(bits).unwrap_or(0))?.bits(),
        Helper::ArrayLiteral(f, k) => exe.jit_array_literal(a, f, k as usize)?.bits(),
        Helper::EmptyArray => Value::Object(a.array(Vec::new())).bits(),
        Helper::Array => Value::Object(a.array((0..ops.len()).map(v).collect())).bits(),
        Helper::Iterator => a.iterator_object(v(0))?.bits(),
        Helper::PlainArrays => a.iterates_arrays()?.into(),
        Helper::PlainArray => a.iterates_as_array(v(0))?.into(),
        Helper::ArrayIterator => iterator(a, v(0), v(1)).bits(),
        Helper::ArrayNext => next(a).bits(),
        Helper::Step => {
            if v(1).as_number().unwrap_or(0.0) < a.length_of_array_like(v(0))? {
                a.get_keyed(v(0), v(1))?.bits()
            } else {
                ValueBits::UNINIT
            }
        }
        Helper::Next(string) => {
            let o = v(0).as_object().expect("the receiver is checked");
            let next = if string { a.string_iter_step(o)? } else { a.array_iter_step(o)? };
            next.map_or(ValueBits::UNINIT, Value::bits)
        }
        Helper::Throw(again) => return Err(if again { a.rethrow(v(0)) } else { a.throw_value(v(0)) }),
        Helper::DefineKeyed(named) => {
            Executor::jit_define_keyed(a, v(0), v(1), v(2), named)?;
            0
        }
        Helper::Constant(f, k) => match exe.jit_function(f).constant(k as usize) {
            Some(j8bytecode::Constant::String(s)) => Value::String(a.constant_string(exe.jit_function(f).constant_strings(a), k, s)).bits(),
            Some(j8bytecode::Constant::Utf16(u)) => Value::String(a.constant_units(exe.jit_function(f).constant_strings(a), k, u)).bits(),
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
            let site = jit.site(k);
            let Some(v) = exe.jit_global_peek(a, site.func, site.pc as usize) else { return Ok(MISS) };
            if let Some(want) = site.expect
                && v.as_object().and_then(|o| o.closure()).is_none_or(|c| c.func != want)
            {
                return Ok(MISS);
            }
            if !exe.jit_global_is_let(a, site.func, site.pc as usize) {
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
        return u64::from(a.stop.is_set() || exe.jit_stands_by());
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
        ctx.stack_floor = Jit::stack_floor(unsafe { ctx.parts() }.1);
    }
    u64::from(frame < ctx.stack_floor)
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_deopt(ctx: *mut Ctx, frame: u64) -> u64 {
        deopt(ctx, frame)
    }
}

/// Machine code has left: goes on in the interpreter. Of native code, what the call gives.
fn deopt(ctx: *mut Ctx, frame: u64) -> u64 {
    let ctx = unsafe { &mut *ctx };
    let jit = ctx.jit();
    jit.reach(ctx.epoch);
    let d = jit.left(ctx);
    if d.is_linked() {
        // Its frames are the interpreter's from here on
        // SAFETY: the code is on the stack until this returns, and who it called has set its record again
        ctx.held = unsafe { (ctx.held as usize as *const u64).byte_offset(Record::OUTER as isize).read() };
    }
    let mut entry = (!ctx.entry.is_null()).then(|| unsafe { ctx.entry() });
    let handed = entry.as_ref().map_or(!ctx.over.is_empty(), |e| e.has_handed());
    // In the order the machine code leaves: nothing else of this context runs before all that waited has left
    let collected = ctx.collected.pop();
    assert!(!handed && collected.is_none() || d.reason == Reason::Throw, "only a call hands over or collects");
    let reason = match &collected {
        _ if handed => Reason::Handed,
        Some(_) if ctx.error.is_none() => Reason::Collected,
        _ => d.reason,
    };
    // An instruction that threw or called has run; one that machine code leaves at runs again and is charged then.
    ctx.engine.budget -= i64::from(d.owed) + i64::from(d.reason == Reason::Throw);
    let (exe, a) = unsafe { ctx.parts() };
    jit.learn(exe, &d, reason);
    let frames = collected.unwrap_or_else(|| frames(a, &d));
    ctx.epoch = jit.bump();
    let throw = if reason == Reason::Throw { ctx.error.take() } else { None };
    // An interpreter entered the outermost code. The frames then go back to that interpreter rather than into a nested execute: it is not beneath a raw
    // frame there, so it can serve the collection or interrupt the poll stopped for.
    if (!d.is_native() || frame == ctx.outermost)
        && let Some(e) = entry
    {
        e.resume(frames);
        ctx.resumed = true;
        ctx.error = throw;
        return 0;
    }
    if let Some(e) = &mut entry
        && (handed || matches!(reason, Reason::Poll | Reason::Depth | Reason::Collected) && e.hands_over())
    {
        // The code that called this one leaves in turn
        return match e.hand_over(frames) {
            Ok(()) => ctx.handed(),
            Err(err) => ctx.fail(err),
        };
    }
    if entry.is_none() && (handed || reason == Reason::Poll && exe.jit_hands_over()) {
        // As above, up to the native that called the outermost one
        // SAFETY: as in `wait`
        ctx.over.push(unsafe { core::mem::transmute::<Vec<DeoptFrame<'_>>, Vec<DeoptFrame<'static>>>(frames) });
        return ctx.handed();
    }
    ctx.pending = 0;
    let thrown = match throw {
        Some(Error::Exception) => Some(a.take_exception()),
        Some(other) => return ctx.fail(other),
        None => None,
    };
    let r = ctx.wait(a, true, |a, _| match entry {
        Some(e) => e.resume_called(frames, thrown),
        None => exe.resume_frames(a, frames, thrown).map(Some),
    });
    if d.reason == Reason::Poll || a.stop.is_set() {
        // What these frames could not serve is for the caller's next poll, which the budget granted here would put off
        ctx.poll_soon();
    }
    ctx.give(r)
}

/// The iterator of an array that machine code went through up to `index`.
fn iterator<'scope>(a: &Scope<'scope, '_>, array: Value<'scope>, index: Value<'scope>) -> Value<'scope> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an index")]
    let index = index.as_number().unwrap_or(0.0) as usize;
    let state = j8framework::IteratorState::Array { target: Some(array), index, kind: j8framework::IterKind::Values };
    Value::Object(a.builtin_iterator(state))
}

fn next<'scope>(a: &Scope<'scope, '_>) -> Value<'scope> {
    a.context.builtin_nexts.get()[0].map_or(Value::Undefined, Value::Object)
}

/// The frames to go on with, after making the objects and doing the stores that machine code put off.
fn frames<'scope>(a: &mut Scope<'scope, '_>, d: &Exit) -> Vec<DeoptFrame<'scope>> {
    let st = d.state();
    let get = |v: u32| -> Value<'scope> {
        let (bits, rep) = d.value(v);
        unsafe { value(rep, bits) }
    };
    let slot = |objects: &[Value<'scope>], s: &Slot| -> Value<'scope> {
        match *s {
            Slot::Value(v) => get(v),
            Slot::Object(i) => objects[i as usize],
            Slot::Dead => Value::Undefined,
        }
    };
    let mut objects: Vec<Value<'scope>> = Vec::with_capacity(st.objects.len());
    for o in &st.objects {
        let mut fields: Vec<Value<'scope>> = o.fields.iter().map(|s| slot(&objects, s)).collect();
        let shape = match &o.kind {
            Made::Shape(shape) => shape,
            other => {
                objects.push(match other {
                    Made::Iterator => iterator(a, fields[0], fields[1]),
                    Made::Next => next(a),
                    _ => Value::Object(a.array(fields)),
                });
                continue;
            }
        };
        let proto = fields.remove(0).as_object();
        let made = ObjectData::ordinary(a.mc, proto, fields.len());
        if let Some(s) = shape {
            made.fill(a.mc, unsafe { s.handle() }, fields.into_iter().map(PropSlot::Data));
        }
        objects.push(Value::Object(made));
    }
    let slot = |s: &Slot| slot(&objects, s);
    for (c, i, s) in &st.writes {
        if let Some(env) = get(*c).as_context() {
            j8framework::Env::set(env, a.mc, usize::try_from(*i).expect("a slot"), slot(s));
        }
    }
    let frame = |f: &Frame<<Js as Language>::Func, Vec<Slot>>| {
        // The last is for what nobody reads
        let (slots, rest) = f.slots.split_at(f.slots.len() - 1 - f.func.rest);
        let (own, constructed) = slots.split_at(slots.len() - if f.func.construct { 2 } else { 0 });
        DeoptFrame {
            func: f.func.id,
            pc: f.pc as usize,
            regs: own.iter().map(slot).collect(),
            argc: f.func.argc.map_or(usize::MAX, |n| n as usize),
            construct: if let [target, this] = constructed { Some((slot(target), slot(this))) } else { None },
            rest: rest[..f.func.rest].iter().map(slot).collect(),
        }
    };
    st.frames.iter().map(frame).collect()
}

sysv! {
    #[unsafe(no_mangle)]
    pub fn j8_interp(ctx: *mut Ctx, callee: u64, this: u64, a0: u64, a1: u64, a2: u64) -> u64 {
        interp(ctx, callee, this, a0, a1, a2)
    }
}

fn interp(ctx: *mut Ctx, callee: u64, this: u64, a0: u64, a1: u64, a2: u64) -> u64 {
    let ctx = unsafe { &mut *ctx };
    let given = ctx.args;
    let jit = ctx.jit();
    jit.reach(ctx.epoch);
    let (exe, a) = unsafe { ctx.parts() };
    let (f, t) = unsafe { (val(callee), passed(this)) };
    if let Some(c) = f.as_object().and_then(|o| o.closure()) {
        jit.native_hot(exe, a, c.func);
    }
    let n = f.as_object().and_then(|o| o.closure()).map_or(REGISTER_ARGS, |c| exe.jit_function(c.func).params()).min(NATIVE_ARGS);
    let args: [Value<'_>; NATIVE_ARGS] = core::array::from_fn(|i| match i {
        0 => unsafe { passed(a0) },
        1 => unsafe { passed(a1) },
        2 => unsafe { passed(a2) },
        _ if i < n => unsafe { passed(given[2 + i]) },
        _ => Value::Undefined,
    });
    ctx.call(f, t, &args[..n], true)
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
