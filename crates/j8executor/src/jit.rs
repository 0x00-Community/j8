//! The interface of an optimizing tier: when the interpreters of JavaScript and WebAssembly ask it, the view of a
//! JavaScript function and its feedback it compiles from, and the frames it hands back when it deoptimizes.
//!
//! Registers are the frame's window (Discussion #153, 5a): compiled code reads `r0…` from it when it is entered and,
//! when it deoptimizes, writes every register of every frame it had inlined back into windows of the value stack.

use alloc::vec::Vec;
use core::cell::Cell;
use core::ops::ControlFlow;
use core::ptr::NonNull;

use j8bytecode::{Code, Constant, Insn, Op};
use j8framework::{Callback, Closure, ContextKind, Error, FuncId, JsEnv, JsObject, Property, Scope, ShapeKey, Value};

pub use crate::ic::{CallSeen, Elements, GlobalFeedback, PropertyFeedback, PropertyWay, PropertyWays, StringFeedback, TypeHistory};
use crate::ic::{GlobalIc, Ic};
use crate::{Args, Budget, Executor, Frame, Loaded, LoadedRef, Machine, Mutability, NO_IC, NO_RESULT, Opening, Outcome, State, Waiting, WasmJitFunction};

/// An optimizing tier, for JavaScript and WebAssembly.
///
/// A JavaScript function's machine code runs on the interpreter's frame and may give it back at any instruction, so the
/// tier runs it itself; a WebAssembly function's is a plain function, which the executor calls.
pub trait Tier {
    /// The number of calls or loop back-edges after which a function is compiled.
    fn threshold(&self) -> u32;

    /// The running frame has just been entered (its `pc` is 0) and its function is hot: run it, or decline.
    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered;

    /// The running frame took the back edge of the loop instruction `at` and the loop is hot: continue it in
    /// compiled code from the loop's header, or decline.
    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered;

    /// `callee`, which a native will call again and again with `this`, ready to be run as machine code without a frame of the
    /// interpreter; `None` when it never is.
    fn callback<'scope>(&self, _exe: &Executor<'_>, _a: &mut Scope<'scope, '_>, _callee: Value<'scope>, _this: Value<'scope>) -> Option<Callback<'scope>> {
        None
    }

    /// Whether the tier can give the frames of all the machine code that runs in `context` and waits for a call (see [`Executor::jit_waits`]).
    fn knows(&self, _context: NonNull<()>) -> bool {
        false
    }

    /// The frames of that machine code, for each piece of it, innermost last. It is not gone on with then.
    fn frames<'scope>(&self, _a: &mut Scope<'scope, '_>, _context: NonNull<()>) -> Vec<Vec<DeoptFrame<'scope>>> {
        Vec::new()
    }

    /// A debugger begins to wait for something, or no longer does. Until then it is not asked for machine code, and that which runs is to enter no other
    /// and to leave at the next back edge or return to it.
    fn stand_by(&self, _on: bool) {}

    /// Where the functions are that machine code runs in `context` and that wait for a call, innermost first, until `see` has enough.
    fn running(&self, _context: NonNull<()>, _see: &mut dyn FnMut(WaitsAt) -> ControlFlow<()>) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    /// The machine code of WebAssembly function `f`, which is hot. It is asked for again until it is there or never will
    /// be.
    fn wasm(&self, _f: WasmJitFunction) -> Compiled<u64> {
        Compiled::Never
    }
}

/// A function that waits for a call it makes at `pc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitsAt {
    pub func: FuncId,
    pub pc: usize,
    pub construct: bool,
}

/// What there is of a piece of machine code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compiled<T> {
    Ready(T),
    /// It is being compiled.
    Later,
    Never,
}

/// What the tier did with a frame.
#[derive(Debug)]
pub enum Tiered {
    /// Not ready: the interpreter goes on and asks again after `Executor::PATIENCE` calls and rounds.
    Later,
    /// Nothing: the interpreter goes on.
    Interpret,
    /// It ran: the frames to continue are on the stack (see `Entry::returned` and `Entry::resume`).
    Resumed,
    Threw(Error),
}

/// Isolate-thread view of a loaded function; `!Send` and `!Sync` because lazy execution data and feedback cells are
/// only modified or inspected on the isolate thread.
///
/// ```compile_fail,E0277
/// fn assert_send<T: Send>() {}
/// assert_send::<j8executor::JitFunction<'_>>();
/// ```
#[derive(Clone, Copy)]
pub struct Function<'e>(&'e Loaded, core::marker::PhantomData<*const ()>);

/// The scope of a context the function creates: the shape and the number of slots.
#[derive(Clone, Copy, Debug)]
pub struct ScopeLayout {
    pub shape: j8framework::ShapeId,
    pub slots: usize,
}

impl<'e> Function<'e> {
    pub fn id(self) -> FuncId {
        self.0.id
    }

    pub fn code(self) -> &'e Code {
        &self.0.body().code
    }

    /// 0 for one that was never called, whose code is not made yet.
    pub fn len(self) -> usize {
        self.0.body.get().map_or(0, |b| b.code.insns.len())
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub fn insn(self, pc: usize) -> Insn {
        self.0.body().code.insns[pc]
    }

    /// The first `Return` of one that has run: where the interpreter takes over what machine code returned.
    pub fn first_return(self) -> Option<usize> {
        self.0.prepared.get()?.first_return
    }

    /// The number of declared parameters, `r2…`.
    pub fn params(self) -> usize {
        usize::from(self.0.body.get().map_or_else(|| self.0.later.as_ref().map_or(0, |d| d.params), |b| b.code.params))
    }

    /// The number of registers of a frame, at least `r0`, `r1` and the parameters.
    pub fn registers(self) -> usize {
        usize::from(self.0.body().code.registers).max(2 + self.params())
    }

    pub fn constant(self, k: usize) -> Option<&'e Constant> {
        self.0.body().code.constants.get(k)
    }

    /// What holds the strings of its string constants, for `Scope::constant_string`.
    pub fn constant_strings(self, a: &Scope<'_, '_>) -> j8framework::ConstantStringsKey {
        self.0.constant_strings(a)
    }

    /// The name constant `k`, empty when it is not a string.
    pub fn name(self, k: usize) -> &'e str {
        Executor::name_at(self.0, k)
    }

    fn feedback_of(self, pc: usize, ops: &[Op]) -> Option<usize> {
        let p = self.0.prepared.get()?;
        let op = self.0.body().code.insns.get(pc)?.op()?;
        let i = *p.feedback.get(pc)?;
        (ops.contains(&op) && i != NO_IC).then_some(i as usize)
    }

    /// Machine code met what it did not expect: the interpreter records again what the function's instructions see.
    pub fn relearn(self) {
        if let Some(p) = self.0.prepared.get() {
            p.relearn();
        }
    }

    const PROPERTY: [Op; 9] = [Op::GetNamed, Op::SetNamed, Op::SetNamedSloppy, Op::DefineNamed, Op::CallNamed, Op::GetPrivate, Op::SetPrivate, Op::DefinePrivate, Op::HasPrivate];

    const GLOBAL: [Op; 5] = [Op::LoadGlobal, Op::LoadGlobalTypeof, Op::StoreGlobal, Op::StoreGlobalSloppy, Op::CallGlobal];

    fn property_ic(self, pc: usize) -> Option<&'e Ic> {
        self.0.prepared.get()?.ics.get(self.feedback_of(pc, &Self::PROPERTY)?)
    }

    /// Loads the name constant `k` of `obj` as the instruction `pc` does, through its cache.
    pub fn get_named<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, obj: Value<'scope>, k: usize) -> Result<Value<'scope>, Error> {
        match self.property_ic(pc) {
            Some(ic) if let Some(getter) = obj.as_object().and_then(|o| ic.getter(o)) => a.call(getter.into(), obj, &[]),
            Some(ic) => Executor::get_named(a, ic, obj, self.name(k)),
            None => a.get_named(obj, self.name(k)),
        }
    }

    /// What [`Self::get_named`] gives when that runs no code of the script.
    pub fn peek_named<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, obj: Value<'scope>, k: usize) -> Option<Value<'scope>> {
        let (o, name) = (obj.as_object(), self.name(k));
        let ic = self.property_ic(pc);
        if let Some(v) = o.zip(ic).and_then(|(o, ic)| ic.get(o)) {
            return Some(v);
        }
        let v = a.peek_named(obj, name)?;
        if let (Some(o), Some(ic)) = (o, ic) {
            ic.fill_get(a.mc, o, name);
        }
        Some(v)
    }

    /// Assigns the name constant `k` of `obj` as the instruction `pc` does, through its cache.
    pub fn set_named<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, obj: Value<'scope>, k: usize, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        match self.property_ic(pc) {
            Some(ic) if let Some(setter) = obj.as_object().and_then(|o| ic.setter(o)) => a.call(setter.into(), obj, &[v]).map(drop),
            Some(ic) => Executor::set_named(a, ic, obj, self.name(k), v, strict),
            None => a.put_named(obj, self.name(k), v, strict),
        }
    }

    /// Defines the name constant `k` on `o` as the instruction `pc` does, through its cache.
    pub fn define_named<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, o: JsObject<'scope>, k: usize, v: Value<'scope>) -> Result<(), Error> {
        match self.property_ic(pc) {
            Some(ic) => Executor::define_named(a, ic, o, self.name(k), v),
            None => a.define(o, self.name(k), Property::data(v)),
        }
    }

    /// Whether some instruction was run that leaves a trace of it.
    pub fn has_run(self) -> bool {
        self.0.prepared.get().is_some_and(|p| p.ics.iter().any(Ic::has_run) || p.globals.iter().any(GlobalIc::has_run) || p.calls.iter().any(|(_, c)| c.seen() != CallSeen::None))
    }

    /// Whether the instruction at `pc` is one that leaves a trace when it runs, and left none.
    pub fn is_unrun(self, pc: usize) -> bool {
        let property = self.property_ic(pc);
        let global = self.feedback_of(pc, &Self::GLOBAL).and_then(|i| self.0.prepared.get()?.globals.get(i));
        let call = self.0.prepared.get().and_then(|p| p.call_ic(pc));
        match (property, global, call) {
            (Some(ic), ..) => !ic.has_run(),
            (_, Some(ic), _) => !ic.has_run(),
            (.., Some(ic)) => ic.seen() == CallSeen::None,
            _ => false,
        }
    }

    /// The property feedback of the named access at `pc`: a named load or store, or the method load of a named call.
    pub fn property(self, pc: usize) -> Option<PropertyFeedback> {
        self.property_ic(pc)?.feedback()
    }

    /// Where the load at `pc` found the property in what it met.
    pub fn ways(self, pc: usize) -> Option<PropertyWays> {
        Some(self.property_ic(pc)?.ways())
    }

    /// The number of the private name the access at `pc` was of, and where it was found.
    pub fn private(self, pc: usize) -> Option<(u64, PropertyFeedback)> {
        let ic = self.property_ic(pc)?;
        Some((ic.private()?, ic.feedback()?))
    }

    /// `obj[key]` for a private name as the instruction `pc` does it, through its cache.
    pub fn get_private<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, obj: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        Executor::get_private(a, self.private_ic(pc), obj, key)
    }

    /// Whether `obj` has the private name `key`, as the instruction `pc` does it, through its cache.
    pub fn has_private<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, obj: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        Executor::has_private(a, self.private_ic(pc), obj, key)
    }

    /// `obj[key] = v` for a private name as the instruction `pc` does it, or that the object gets it.
    pub fn store_private<'scope>(self, a: &mut Scope<'scope, '_>, pc: usize, [obj, key, v]: [Value<'scope>; 3], define: bool) -> Result<(), Error> {
        let ic = self.private_ic(pc);
        if define { Executor::define_private(a, ic, obj, key, v) } else { Executor::set_private(a, ic, obj, key, v) }
    }

    fn private_ic(self, pc: usize) -> &'e Ic {
        self.property_ic(pc).expect("the cache of an instruction that ran")
    }

    /// Whether the named load at `pc` was of the length of arrays only.
    pub fn is_array_length(self, pc: usize) -> bool {
        self.property_ic(pc).is_some_and(Ic::is_array_length)
    }

    /// The feedback of a named load at `pc` from a string.
    pub fn string_property(self, pc: usize) -> Option<StringFeedback> {
        self.property_ic(pc)?.string_feedback()
    }

    /// The global feedback of the global access at `pc`.
    pub fn global(self, pc: usize) -> Option<GlobalFeedback> {
        let i = self.feedback_of(pc, &Self::GLOBAL)?;
        self.0.prepared.get()?.globals.get(i)?.feedback()
    }

    const KEYED: [Op; 3] = [Op::GetKeyed, Op::SetKeyed, Op::SetKeyedSloppy];

    /// What the keyed access at `pc` has seen (`Elements` bits).
    pub fn elements(self, pc: usize) -> u8 {
        self.feedback_of(pc, &Self::KEYED).and_then(|i| self.0.prepared.get()?.types.get(i)).map_or(0, TypeHistory::seen)
    }

    /// The kind of elements of the typed arrays the keyed access at `pc` was of, when all were of one.
    pub fn element_kind(self, pc: usize) -> Option<j8framework::ElementKind> {
        self.feedback_of(pc, &Self::KEYED).and_then(|i| self.0.prepared.get()?.types.get(i))?.element_kind()
    }

    /// Records for the keyed access at `pc`, which machine code runs, what it is of.
    #[cold]
    #[inline(never)]
    pub fn record_element(self, pc: usize, target: Value<'_>, key: Value<'_>) {
        if let Some(t) = self.feedback_of(pc, &Self::KEYED).and_then(|i| self.0.prepared.get()?.types.get(i)) {
            t.record_element(target, key);
        }
    }

    /// The operand and result types the arithmetic or compare instruction at `pc` has seen (`TypeHistory` bits), 0
    /// when it has none or never ran.
    pub fn types(self, pc: usize) -> u8 {
        let Some(p) = self.0.prepared.get() else { return 0 };
        let Some(op) = self.0.body().code.insns.get(pc).and_then(|w| w.op()) else { return 0 };
        if op.spec().feedback() != j8bytecode::FeedbackKind::TypeHistory {
            return 0;
        }
        p.types.get(p.feedback[pc] as usize).map_or(0, TypeHistory::seen)
    }

    /// What the call at `pc` has called.
    pub fn call(self, pc: usize) -> CallSeen {
        self.0.prepared.get().and_then(|p| p.call_ic(pc)).map_or(CallSeen::None, crate::ic::CallIc::seen)
    }

    /// The number of times the loop instruction at `pc` took its back edge.
    pub fn loop_count(self, pc: usize) -> u32 {
        let Some(p) = self.0.prepared.get() else { return 0 };
        match self.0.body().code.insns.get(pc).and_then(|w| w.op()) {
            Some(Op::JumpLoop | Op::LoopInc) => p.loop_counter(pc).get(),
            _ => 0,
        }
    }

    /// The shape an object literal built from boilerplate `k` had.
    pub fn literal_shape(self, k: usize) -> Option<ShapeKey> {
        self.0.prepared.get()?.literals.get(k)?.get()
    }

    pub fn scope(self, k: usize) -> Option<ScopeLayout> {
        let (shape, n) = self.0.scope_shape(k)?;
        Some(ScopeLayout { shape, slots: n as usize })
    }

    pub fn function_scope(self) -> Option<j8framework::ShapeId> {
        self.0.body.get()?.scope
    }

    /// The feedback of `prototype` loads from the function: what `new` reads.
    pub fn prototype(self) -> Option<PropertyFeedback> {
        self.0.prototype.get()?.feedback()
    }

    pub fn instance_size(self) -> usize {
        usize::from(self.0.instance_size.get())
    }

    /// Neither a class constructor, a generator, an async function nor a function that keeps its arguments or
    /// extends its scope: a frame of it is only its registers.
    pub fn plain(self) -> bool {
        !self.0.class_constructor && self.registers_only()
    }

    /// Neither a generator, an async function nor a function that keeps its arguments or extends its scope: a frame of
    /// it is its registers and its header, so a deoptimization can rebuild it (a class constructor may be one).
    pub fn registers_only(self) -> bool {
        self.rebuilds() && !self.0.prepared().keeps_args
    }

    /// As [`registers_only`](Self::registers_only), but for a rest parameter, which a deoptimization needs the arguments of.
    pub fn takes_rest(self) -> bool {
        let others = |w: &Insn| matches!(w.op(), Some(Op::NewMappedArguments | Op::NewUnmappedArguments | Op::ConstructForward));
        self.rebuilds() && self.0.prepared().keeps_args && !self.0.body().code.insns.iter().any(others)
    }

    fn rebuilds(self) -> bool {
        let l = self.0;
        !(l.generator || l.asynchronous || l.body().extension)
    }

    /// The instruction at `pc` when it is a call or may call an accessor, whose result [`DeoptFrame::returned`] can take.
    pub fn call_at(self, pc: usize) -> Option<Op> {
        let w = *self.0.body().code.insns.get(pc)?;
        Called::by(w).and(w.op())
    }

    /// Where what the instruction `pc` throws is caught, and the register that has it there.
    pub fn handler(self, pc: u32) -> Option<(u32, usize)> {
        self.0.body().code.handler_at(pc).map(|h| (h.handler, usize::try_from(h.context).unwrap_or(0)))
    }

    pub fn extension(self) -> bool {
        self.0.body().extension
    }

    pub fn constructs(self) -> bool {
        self.0.constructs
    }

    pub fn class_constructor(self) -> bool {
        self.0.class_constructor
    }

    pub fn derived(self) -> bool {
        self.0.derived
    }

    /// A sloppy function: an undefined or null receiver becomes the global object.
    pub fn wraps_this(self) -> bool {
        self.0.wraps_this
    }

    pub fn strict(self) -> bool {
        self.0.func.strict
    }

    /// The tier's word for the function: whether it is hot, compiled or never to be compiled is the tier's business.
    pub fn tier_word(self) -> &'e Cell<u32> {
        &self.0.tier
    }

    pub fn is_prepared(self) -> bool {
        self.0.prepared.get().is_some()
    }
}

/// A frame the tier hands back: the registers of its window, the instruction to continue at and, for a frame the
/// tier had inlined, how its caller called it.
pub struct DeoptFrame<'scope> {
    pub func: FuncId,
    pub pc: usize,
    /// `r0…`: the callee, the receiver, the parameters, then the rest.
    pub regs: Vec<Value<'scope>>,
    /// The number of arguments, `usize::MAX` when the frame keeps the one it had.
    pub argc: usize,
    /// new.target and the constructed `this` when the frame constructs.
    pub construct: Option<(Value<'scope>, Value<'scope>)>,
    /// The arguments behind the parameters, of a function that has yet to make an array of them.
    pub rest: Vec<Value<'scope>>,
}

impl<'scope> DeoptFrame<'scope> {
    pub(crate) fn values(&mut self) -> impl Iterator<Item = &mut Value<'scope>> {
        self.regs.iter_mut().chain(self.construct.iter_mut().flat_map(|(target, this)| [target, this])).chain(&mut self.rest)
    }

    /// The call it is at gave `v`: it goes on behind that.
    pub fn returned(&mut self, f: Function<'_>, v: Value<'scope>) {
        if let Some(r) = Called::by(f.insn(self.pc)).expect("only a call waits").ret.and_then(|r| self.regs.get_mut(r)) {
            *r = v;
        }
        self.pc += 1;
    }
}

/// What an instruction that calls does with the registers of its frame.
struct Called {
    /// Where the window of what is called starts; `None`: behind the registers, for an accessor.
    window: Option<usize>,
    /// Where the result goes; `None`: nowhere, for a setter.
    ret: Option<usize>,
}

impl Called {
    /// `None` for an instruction that calls nothing.
    fn by(w: Insn) -> Option<Self> {
        let (d, b) = (usize::from(w.d()), usize::from(w.b()));
        let (window, ret) = match w.op()? {
            Op::Call | Op::CallSpread | Op::Construct => (Some(b), Some(d)),
            Op::CallNamed | Op::CallGlobal => (Some(b), Some(b)),
            Op::GetNamed | Op::LoadGlobal | Op::LoadGlobalTypeof => (None, Some(d)),
            Op::SetNamed | Op::SetNamedSloppy => (None, None),
            _ => return None,
        };
        Some(Self { window, ret })
    }

    /// Where the window of what the instruction `pc` of the frame `f` calls starts and its result goes, among all registers.
    fn places(f: &Frame, pc: usize) -> (usize, usize) {
        // SAFETY: a waiting frame's code is alive
        let w = unsafe { f.loaded.get() }.body().code.insns[pc];
        let Self { window, ret } = Self::by(w).expect("only a call has frames on top");
        (window.map_or(f.top, |w| f.base + w), ret.map_or(NO_RESULT, |r| f.base + r))
    }
}

/// The interpreter's state while the tier runs a frame.
pub struct Entry<'r, 'scope, 'x, 'b, 'p> {
    pub(crate) exe: &'r Executor<'p>,
    pub(crate) a: &'r mut Scope<'scope, 'x>,
    pub(crate) st: &'r mut State<'scope>,
    pub(crate) budget: &'r mut Budget<'b>,
    pub(crate) handed: Option<Handed<'scope>>,
}

/// The frames of a call that machine code made and that is not done: the machine code has yet to leave, then they go on top of its own.
pub(crate) struct Handed<'scope> {
    /// What each caller in between added is behind what it called, so that a deep recursion does not move its frames at every step
    st: State<'scope>,
    /// Where in the registers, the headers and the frames of `st` those of each caller start
    callers: Vec<[usize; 3]>,
    /// The values are not where a collection would see them, so none may run before they are.
    generation: u64,
}

impl<'r, 'scope, 'x, 'p> Entry<'r, 'scope, 'x, '_, 'p> {
    pub fn executor(&self) -> &'r Executor<'p> {
        self.exe
    }

    pub fn scope(&mut self) -> &mut Scope<'scope, 'x> {
        self.a
    }

    pub fn function(&self) -> Function<'r> {
        Function(unsafe { self.st.f().loaded.get() }, core::marker::PhantomData)
    }

    /// `r0` of the running frame. The window holds `Function::registers` values and stays in place while the tier
    /// runs, until it calls `returned` or `resume`.
    pub fn window(&mut self) -> *mut Value<'scope> {
        let base = self.st.f().base;
        self.st.regs.as_mut_ptr().wrapping_add(base)
    }

    /// new.target and the constructed `this` of the running frame: the frame header (5b).
    pub fn header(&mut self) -> *mut Value<'scope> {
        let side = self.st.f().side;
        self.st.side.as_mut_ptr().wrapping_add(side)
    }

    pub fn constructing(&self) -> bool {
        self.st.f().construct
    }

    pub fn argc(&self) -> usize {
        self.st.f().argc
    }

    /// The arguments behind the parameters, of a running frame that keeps them.
    pub fn rest(&self) -> Vec<Value<'scope>> {
        let params = self.function().params();
        self.st.f().args(&self.st.side).split_off(params.min(self.argc()))
    }

    pub fn depth(&self) -> usize {
        self.st.level()
    }

    /// Charges what is owed (`Executor::owe`); true when the execution has to stop for an interrupt, a collection or a
    /// pause.
    pub fn halts(&mut self) -> bool {
        self.exe.charge_owed(self.a, self.budget);
        let halts = if self.budget.stop.is_set() { self.budget.refill() } else { self.budget.spent() };
        halts || self.exe.watched()
    }

    /// The running frame returned `v` at its `return` instruction `pc`: the interpreter runs that instruction with
    /// `v` in its register. The other registers still hold what they did when machine code took over; nothing reads
    /// them again, so they are cleared: a collection before that instruction would keep what they refer to.
    pub fn returned(&mut self, pc: usize, v: Value<'scope>) {
        let f = *self.st.f();
        let w = unsafe { f.loaded.get() }.body().code.insns[pc];
        self.st.regs[f.base..f.top].fill(Value::Undefined);
        self.st.regs[f.base + usize::from(w.a())] = v;
        let top = self.st.f_mut();
        top.pc = pc;
        top.insn = pc;
        // Machine code has charged it
        self.budget.tick += 1;
    }

    /// Whether the frames of a call from this machine code can be handed to the interpreter that entered it: between that interpreter and the host, or
    /// who takes over its own frames, there is no native.
    pub fn hands_over(&self) -> bool {
        self.budget.lent && !self.exe.watched() || self.exe.jit_hands_over()
    }

    /// Whether a call was handed over, for which the machine code has to leave.
    pub fn has_handed(&self) -> bool {
        self.handed.is_some()
    }

    /// Calls `callee` for machine code, which may be `safe`: nothing it has is used again but what `Executor::jit_waits` keeps. `None` when the call
    /// stopped for the host's turn or a collection and is handed over.
    pub fn call(&mut self, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>], safe: bool) -> Result<Option<Value<'scope>>, Error> {
        let exe = self.exe;
        let closure = callee.as_object().and_then(|o| o.closure()).map(|c| (exe.code(&c), c)).filter(|(code, _)| !code.class_constructor && self.hands_over());
        self.a.gc_safe.set(safe && closure.is_none());
        let Some((code, closure)) = closure else { return self.a.call(callee, this, args).map(Some) };
        let level = exe.deeper(self.a)?;
        self.a.check_stack()?;
        exe.ready(self.a, code)?;
        let mut st = exe.state_for(self.a, code, closure, callee, this, Args::Values(args), Opening::Call);
        self.run_lent(&mut st, level)
    }

    /// [`Executor::resume_frames`] for machine code that this machine code called; `None` as for [`Self::call`].
    pub fn resume_called(&mut self, frames: Vec<DeoptFrame<'scope>>, throw: Option<Value<'scope>>) -> Result<Option<Value<'scope>>, Error> {
        if !self.hands_over() {
            return self.exe.resume_frames(self.a, frames, throw).map(Some);
        }
        let level = self.exe.deeper(self.a)?;
        let mut st = self.exe.state_of(self.a, frames, throw)?;
        self.run_lent(&mut st, level)
    }

    fn run_lent(&mut self, st: &mut State<'scope>, level: usize) -> Result<Option<Value<'scope>>, Error> {
        let exe = self.exe;
        let had = self.budget.remaining();
        let mut left = had;
        exe.safe_next.set(had.is_none() && exe.raw.get() == 0);
        let r = exe.deep(level, || exe.execute_for(self.a, st, &mut left, true));
        if let (Some(had), Some(left)) = (had, left) {
            self.budget.charge(had.saturating_sub(left));
        }
        Ok(match r? {
            Outcome::Return(v) => Some(v),
            Outcome::Paused(st) => {
                self.handed = Some(Handed { st: *st, callers: Vec::new(), generation: self.a.mc.generation() });
                None
            }
        })
    }

    /// Hands over the frames of machine code that this machine code called, below those already handed over.
    pub fn hand_over(&mut self, frames: Vec<DeoptFrame<'scope>>) -> Result<(), Error> {
        let called = self.handed.take();
        let mut st = self.exe.state_of(self.a, frames, None)?;
        self.handed = Some(match called {
            Some(mut called) => {
                called.callers.push([called.st.regs.len(), called.st.side.len(), called.st.frames.len()]);
                called.st.regs.append(&mut st.regs);
                called.st.side.append(&mut st.side);
                called.st.frames.append(&mut st.frames);
                self.exe.recycle(self.a, &mut st);
                called
            }
            None => Handed { st, callers: Vec::new(), generation: self.a.mc.generation() },
        });
        Ok(())
    }

    /// Continues the running frame as `frames[0]`, pushes the frames it had inlined, innermost last, and then those handed over.
    pub fn resume(&mut self, frames: Vec<DeoptFrame<'scope>>) {
        let mut it = frames.into_iter();
        if let Some(first) = it.next() {
            let f = *self.st.f();
            Executor::fill(self.st, &f, first);
        }
        for d in it {
            self.exe.push_deopt(self.a, self.st, d);
        }
        if let Some(called) = self.handed.take() {
            self.exe.take_over(self.a, self.st, called);
        }
    }
}

impl Executor<'_> {
    /// Writes `d` into the frame `f` and continues it at `d.pc`.
    fn fill<'scope>(st: &mut State<'scope>, f: &Frame, d: DeoptFrame<'scope>) {
        let end = (f.base + d.regs.len()).min(f.top);
        st.regs[f.base..end].copy_from_slice(&d.regs[..end - f.base]);
        if let Some((nt, this)) = d.construct {
            st.side[f.side + Frame::NEW_TARGET] = nt;
            st.side[f.side + Frame::THIS] = this;
        }
        let top = st.f_mut();
        (top.pc, top.insn) = (d.pc, d.pc);
        if d.argc != usize::MAX {
            top.argc = d.argc;
        }
    }

    /// Puts the frames of `called` on top of `st`, whose running frame made the call.
    fn take_over<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, called: Handed<'scope>) {
        let Handed { st: mut called, mut callers, generation } = called;
        assert!(self.raw.get() > 0 && generation == a.mc.generation(), "a collection missed the frames handed over");
        while let Some([regs, side, frames]) = callers.pop() {
            Self::put_on(st, &called.regs[regs..], &called.side[side..], &called.frames[frames..]);
            called.regs.truncate(regs);
            called.side.truncate(side);
            called.frames.truncate(frames);
        }
        Self::put_on(st, &called.regs, &called.side, &called.frames);
        if !matches!(called.message.kind(), j8framework::ValueKind::Undefined) {
            st.message = called.message;
        }
        self.recycle(a, &mut called);
    }

    /// Puts `frames` on top of `st`, whose running frame made the call.
    fn put_on<'scope>(st: &mut State<'scope>, regs: &[Value<'scope>], sides: &[Value<'scope>], frames: &[Frame]) {
        let f = *st.f();
        let (base, first) = Called::places(&f, f.pc);
        let side = st.side.len();
        let top = st.f_mut();
        (top.insn, top.pc) = (f.pc, f.pc + 1);
        st.regs.resize(base, Value::Undefined);
        st.regs.extend_from_slice(regs);
        st.side.extend_from_slice(sides);
        st.frames.extend(frames.iter().enumerate().map(|(i, &c)| Frame {
            base: c.base + base,
            top: c.top + base,
            ret: match (i, c.ret) {
                (0, _) => first,
                (_, NO_RESULT) => NO_RESULT,
                (_, ret) => ret + base,
            },
            side: c.side + side,
            ..c
        }));
    }

    /// Pushes the frame of a call the tier had inlined into the running frame: the call instruction is the one
    /// before the caller's `pc`, and the callee's window starts at its `base`. What the callee throws, the caller throws
    /// at the call: the next instruction may be one that another handler is for, or none.
    fn push_deopt<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, d: DeoptFrame<'scope>) {
        st.f_mut().insn = st.f().pc - 1;
        let caller = *st.f();
        let (base, ret) = Called::places(&caller, caller.pc - 1);
        self.push_frame(a, st, base, ret, d);
    }

    /// Pushes a frame of `d.func` with its window at `base` (`r0` need not hold the closure any more: the function
    /// may have reused it).
    fn push_frame<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, base: usize, ret: usize, d: DeoptFrame<'scope>) {
        let l = self.function(d.func);
        a.profiler.enter(d.func);
        let top = base + usize::from(l.body().code.registers).max(2 + usize::from(l.body().code.params));
        if st.regs.len() < top {
            st.regs.resize(top, Value::Undefined);
        }
        st.regs.truncate(top);
        let side = st.side.len();
        let (nt, this) = d.construct.unwrap_or((Value::Undefined, Value::Uninit));
        st.side.extend_from_slice(&[nt, this]);
        if !d.rest.is_empty() {
            // The parameters are in its registers
            st.side.resize(side + Frame::ARGS + usize::from(l.body().code.params), Value::Undefined);
            st.side.extend_from_slice(&d.rest);
        }
        let f = Frame { func: d.func, loaded: LoadedRef::from(l), pc: d.pc, insn: d.pc, base, top, ret, side, argc: d.argc, construct: d.construct.is_some() };
        st.frames.push(f);
        Self::fill(st, &f, d);
    }

    /// Whether nothing but the machine code that runs is raw, so that the interpreter can serve a collection once that has left.
    pub fn jit_hands_over(&self) -> bool {
        !self.watched() && self.raw.get() <= 1
    }

    /// Runs `frames` (outermost first) in the interpreter, as a fresh execution: what a tier that runs outside any
    /// interpreter frame (a native call) does when it deoptimizes. With `throw`, the innermost frame throws it.
    pub fn resume_frames<'scope>(&self, a: &mut Scope<'scope, '_>, frames: Vec<DeoptFrame<'scope>>, throw: Option<Value<'scope>>) -> Result<Value<'scope>, Error> {
        let level = self.deeper(a)?;
        let mut st = self.state_of(a, frames, throw)?;
        self.safe_next.set(self.raw.get() == 0);
        self.run_frame(a, &mut st, level)
    }

    /// An execution of `frames`, outermost first; with `throw`, the innermost throws it.
    fn state_of<'scope>(&self, a: &mut Scope<'scope, '_>, frames: Vec<DeoptFrame<'scope>>, throw: Option<Value<'scope>>) -> Result<State<'scope>, Error> {
        let mut st = self.state(a);
        let mut it = frames.into_iter();
        self.push_frame(a, &mut st, 0, NO_RESULT, it.next().expect("a frame that left"));
        for d in it {
            self.push_deopt(a, &mut st, d);
        }
        if let Some(v) = throw
            && !Self::unwind(&mut st, v)
        {
            self.recycle(a, &mut st);
            return Err(a.throw_value(v));
        }
        Ok(st)
    }

    /// Runs `f`, which the machine code in `context` waits for, and lets it be collected in when nothing but that machine code is raw: the tier then gives its
    /// frames (`Tier::frames`), with which it goes on instead. They are in `frames` then, where those of an earlier collection may be.
    #[inline]
    pub fn jit_waits<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, context: NonNull<()>, frames: &mut Vec<Vec<DeoptFrame<'scope>>>, f: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> R {
        if self.raw.get() != 1 {
            return f(a);
        }
        let outer = self.waits.0.get();
        let waiting = Waiting { context, frames: NonNull::from(frames), outer };
        self.waits.0.set(Some(NonNull::from(&waiting).cast()));
        self.raw.set(0);
        let r = f(a);
        self.raw.set(1);
        self.waits.0.set(outer);
        r
    }

    /// Whether machine code is to leave for the interpreter, as a debugger waits for something.
    pub fn jit_stands_by(&self) -> bool {
        self.watched()
    }

    /// Runs `f`, which is machine code in `context`, so that a stack trace finds what it calls from (`Tier::running`). When it was `entered` by the
    /// interpreter, the outermost function of it is that of the running frame.
    #[inline]
    pub fn jit_running<R>(&self, context: NonNull<()>, entered: bool, f: impl FnOnce() -> R) -> R {
        let outer = self.machines.0.get();
        let machine = Machine { context, entered, caller: self.active.0.get(), outer };
        self.machines.0.set(Some(NonNull::from(&machine)));
        let r = f();
        self.machines.0.set(outer);
        r
    }

    /// Runs `f` as a raw frame: machine code may hold values a collection would not see while a native it calls
    /// makes a safe call, so a collection waits until it is left.
    pub fn jit_raw<R>(&self, stop: &j8framework::Termination, f: impl FnOnce() -> R) -> R {
        let _raw = self.raw_frame(stop);
        f()
    }

    /// Runs machine code of `f` that a native calls: one call deeper, and as a raw frame (`jit_raw`), which does not wait unless the call is `safe`.
    #[inline]
    pub fn jit_call<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, f: FuncId, safe: bool, run: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> Result<R, Error> {
        let level = self.deeper(a)?;
        a.check_stack()?;
        a.profiler.enter(f);
        let _depth = self.at_depth(level);
        let _native = (!safe).then(|| self.raw_frame(a.stop));
        let _raw = self.raw_frame(a.stop);
        Ok(run(a))
    }

    pub fn jit_function(&self, f: FuncId) -> Function<'_> {
        Function(self.function(f), core::marker::PhantomData)
    }

    pub fn jit_closure_function(&self, c: &Closure<'_>) -> Function<'_> {
        Function(self.code(c), core::marker::PhantomData)
    }

    pub fn jit_live_function(&self, f: FuncId) -> Option<Function<'_>> {
        self.live_function(f).map(|l| Function(l, core::marker::PhantomData))
    }

    /// Keeps `shapes` and the code of `codes` alive as long as `f` is: the tier's code for `f` relies on them.
    pub fn jit_keep(&self, f: FuncId, shapes: &[ShapeKey], codes: &[FuncId]) {
        let Some(l) = self.live_function(f) else { return };
        l.jit_shapes.borrow_mut().extend_from_slice(shapes);
        l.jit_codes.borrow_mut().extend(codes.iter().filter_map(|&c| self.live_function(c)).map(Loaded::code));
    }

    pub fn jit_create_closure<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        self.create_closure(a, self.function(f), k, env)
    }

    pub fn jit_object_literal<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize) -> JsObject<'scope> {
        Self::object_literal(a, self.function(f), k)
    }

    pub fn jit_regexp_literal<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, k: usize, bits: u16) -> Result<Value<'scope>, Error> {
        Self::regexp_literal(a, self.function(f), k, bits)
    }

    pub fn jit_array_literal<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, k: usize) -> Result<Value<'scope>, Error> {
        Self::array_literal(a, self.function(f), k)
    }

    pub fn jit_define_keyed<'scope>(a: &mut Scope<'scope, '_>, target: Value<'scope>, key: Value<'scope>, v: Value<'scope>, named: bool) -> Result<(), Error> {
        Self::define_literal(a, target, key, v, named)
    }

    pub fn jit_constant<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, k: usize) -> Value<'scope> {
        Self::pool_value(a, self.function(f), k)
    }

    /// Loads the name constant `k` of `obj` as the instruction at `pc` does, through its cache.
    pub fn jit_named_load<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, pc: usize, obj: Value<'scope>, k: usize) -> Result<Value<'scope>, Error> {
        let f = self.jit_function(f);
        if obj.is_nullish() { self.unread(|| f.get_named(a, pc, obj, k)) } else { f.get_named(a, pc, obj, k) }
    }

    /// Loads global `#k` through the global feedback of the instruction at `pc`.
    pub fn jit_global_load<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, pc: usize, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        let l = self.function(f);
        self.global_load(a, l.prepared().global_ic(pc), Self::global_at(l, pc), inside_typeof)
    }

    /// What [`Self::jit_global_load`] gives when that runs no code of the script, and the value stays until a global is stored.
    pub fn jit_global_peek<'scope>(&self, a: &Scope<'scope, '_>, f: FuncId, pc: usize) -> Option<Value<'scope>> {
        let l = self.function(f);
        self.global_peek(a, l.prepared().global_ic(pc), Self::global_at(l, pc))
    }

    fn global_at(l: &Loaded, pc: usize) -> &str {
        let w = l.body().code.insns[pc];
        Self::name_at(l, if w.op() == Some(Op::CallGlobal) { usize::from(w.d()) } else { w.imm32() as usize })
    }

    /// Whether the global that the instruction at `pc` of `f` names is a script's `let`: the top level of the script writes it in its slot,
    /// so nothing tells that a value kept of it is old.
    pub fn jit_global_is_let(&self, a: &Scope<'_, '_>, f: FuncId, pc: usize) -> bool {
        self.script_slot(a, Self::global_at(self.function(f), pc)).is_some_and(|(_, _, mutability)| mutability == Mutability::Mutable)
    }

    /// Whether `f` is the top level of a script that binds names: what it does with them goes by slots, not by `StoreGlobal`.
    pub fn jit_binds_script(&self, f: FuncId) -> bool {
        self.function(f).body().scope.is_some_and(|s| self.context_shape(s).kind == ContextKind::Script)
    }

    /// Stores `v` in the global that the store at `pc` of `f` names.
    pub fn jit_global_store<'scope>(&self, a: &mut Scope<'scope, '_>, f: FuncId, pc: usize, v: Value<'scope>) -> Result<(), Error> {
        let l = self.function(f);
        let w = l.body().code.insns[pc];
        let name = Self::name_at(l, w.imm32() as usize);
        self.global_store(a, l.prepared().global_ic(pc), name, v, w.op() == Some(Op::StoreGlobal))
    }
}

impl Executor<'_> {
    /// How many calls and rounds of loops go by before the tier is asked again for what was not ready: asking costs more than a round.
    pub const PATIENCE: u32 = 32;

    /// The running frame was just entered: lets the tier run it once its function is hot.
    #[inline(never)]
    pub(crate) fn tier_enter<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>) -> Result<bool, Error> {
        let Some(t) = self.tier() else { return Ok(false) };
        let l: &Loaded = unsafe { st.f().loaded.get() };
        // The top level of a script, module or eval stays interpreted, as it did when only calls entered the tier: a
        // native it calls (eval, a host's runScript) would otherwise run under the tier's raw frame for as long as it
        // runs, and its safe calls could never collect.
        if l.id.0 == l.base + j8bytecode::Unit::MAIN {
            return Ok(false);
        }
        let n = l.calls.get().saturating_add(1);
        l.calls.set(n);
        if l.tier.get() == 0 && n < t.threshold() {
            return Ok(false);
        }
        // Machine code that stops for the host's turn leaves its frames here, and goes on from the innermost with the native stack empty: only this
        // sees how many there are
        Self::within(a, st.level())?;
        let raw = self.raw_frame(a.stop);
        let r = t.enter(&mut Entry { exe: self, a, st, budget, handed: None });
        drop(raw);
        budget.poll_soon();
        match r {
            Tiered::Interpret => Ok(false),
            Tiered::Later => {
                l.calls.set(n.saturating_sub(Self::PATIENCE));
                Ok(false)
            }
            Tiered::Resumed => Ok(true),
            Tiered::Threw(e) => Err(e),
        }
    }

    /// The running frame took the back edge of loop instruction `at`: lets the tier continue it once the loop is
    /// hot.
    #[inline(never)]
    pub(crate) fn tier_osr<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>, count: u32, at: usize) -> Result<bool, Error> {
        let Some(t) = self.tier() else { return Ok(false) };
        if count < t.threshold() {
            return Ok(false);
        }
        let raw = self.raw_frame(a.stop);
        let r = t.osr(&mut Entry { exe: self, a, st, budget, handed: None }, at);
        drop(raw);
        budget.poll_soon();
        match r {
            Tiered::Interpret => {
                // Asking costs as much as a round: once more only after as many as it took to ask first
                let l: &Loaded = unsafe { st.f().loaded.get() };
                l.prepared().loop_counter(at).set(0);
                Ok(false)
            }
            Tiered::Later => {
                let l: &Loaded = unsafe { st.f().loaded.get() };
                l.prepared().loop_counter(at).set(count.saturating_sub(Self::PATIENCE));
                Ok(false)
            }
            Tiered::Resumed => Ok(true),
            Tiered::Threw(e) => Err(e),
        }
    }
}
