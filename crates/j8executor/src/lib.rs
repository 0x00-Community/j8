#![cfg_attr(tail_calls, feature(explicit_tail_calls))]
#![cfg_attr(tail_calls, expect(incomplete_features, reason = "explicit tail calls are what threaded dispatch needs"))]
extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::TypeId;

use core::cell::{Cell, OnceCell, RefCell};
use core::ops::ControlFlow;
use core::ptr::NonNull;

use crate::compiler::{Deferred, Program};
use j8bytecode::{Constant, Context, EvalDeclaration, FeedbackKind, FunctionKind, Intrinsic, LiteralValue, Op, Runtime, ScopeInfo, ScopeType, Unit as CodeUnit};
use j8framework::{
    Closure, Code, Collect, ConstantStrings, ConstantStringsKey, ContextKind, ContextName, ContextShape, Env, Error, ErrorKind, ExternalCharge, FuncId, FunctionInfo, Invoke, JsEnv, JsObject, Lazy,
    ObjectData, ObjectKind, Property, Resume, Scope, ScopeLocal, ShapeId, ShapeKey, Slot, SmallStr, Step, Value, ValueKind,
};
use j8lockfree::SegVec;

mod cache;
mod compiler;
mod cpu;
mod debug;
mod event_loop;
mod ic;
mod interp;
mod interrupt;
mod jit;
mod meter;
mod module;
mod source;
mod wasm;
mod words;
use module::EVAL_FILE;

pub use cache::CodeCache;
pub use compiler::{Compile, CompileWasm, DebugInfo, WasmError, WasmErrorKind};
pub use debug::{Action, Breakpoint, BreakpointId, Debugger, PauseOnExceptions, Paused, Reason, ScopeKind, ScopeView};
pub use event_loop::{BusyReader, CHECK, EventLoop, EventLoopSet, Reclaimer, SLICE, Ticket};
pub use interrupt::Interrupter;
pub use jit::{
    CallSeen, Compiled, DeoptFrame, Elements, Entry, Function as JitFunction, GlobalFeedback, PropertyFeedback, PropertyWay, PropertyWays, ScopeLayout, StringFeedback, Tier, Tiered, TypeHistory,
    WaitsAt,
};
pub use meter::{Meter, Purse, Usage, Verdict};
pub use wasm::{
    CellsBrand, FuncBrand, GlobalBrand, InstanceBrand, MemoryBrand, TableBrand, TagBrand, TypesBrand, WasmCells, WasmCompiled, WasmCtx, WasmEntrance, WasmExtern, WasmFunc, WasmGlobal, WasmHost,
    WasmInstance, WasmInstantiateError, WasmJitFunction, WasmLinkError, WasmMemory, WasmMemoryHandle, WasmModuleHandle, WasmRef, WasmResults, WasmRunning, WasmStore, WasmTable, WasmTag, WasmThrow,
    WasmTrap, WasmTypes, WasmValue, WebAssembly,
};

const STACK_LIMIT: usize = 10_000;

pub struct Depth<'e> {
    cell: &'e Cell<usize>,
    saved: usize,
}

impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.cell.set(self.saved);
    }
}

const REGEXP_FLAGS: [(u8, u16); 8] = [(b'd', 1 << 7), (b'g', 1), (b'i', 1 << 1), (b'm', 1 << 2), (b's', 1 << 5), (b'u', 1 << 4), (b'v', 1 << 8), (b'y', 1 << 3)];

const SCRIPT_THIS: &str = "this";

const MUST_CALL_SUPER: &str = "Must call super constructor in derived class before accessing 'this' or returning from derived constructor";

const RESUME_RETHROW: f64 = 3.0;

const FRAMES_RESERVED: usize = 16;

const SPARE_FRAMES: usize = 8;

const CHECK_STEPS: usize = 8192;

/// No inline cache: the instruction has no property or global feedback.
const NO_IC: u32 = u32::MAX;

/// A frame whose result nobody reads: the bottom frame of an execution.
const NO_RESULT: usize = usize::MAX;

/// Interpreter data and feedback, built the first time a function runs or is inspected.
struct ExecutionData {
    /// The feedback of each instruction, by instruction index: an index into `ics` for property feedback, into
    /// `globals` for global feedback, into `types` for a type history, into `loops` for a back-edge counter, `NO_IC`
    /// for none.
    feedback: Box<[u32]>,
    ics: Box<[ic::Ic]>,
    globals: Box<[ic::GlobalIc]>,
    types: Box<[ic::TypeHistory]>,
    loops: Box<[Cell<u32>]>,
    /// Call feedback, sorted by instruction index (Discussion #153, 6b).
    calls: Box<[(u32, ic::CallIc)]>,
    /// The shape an object literal built from each constant had, by constant index.
    literals: Box<[Cell<Option<ShapeKey>>]>,
    /// The function reads its arguments after the prologue: `arguments`, a rest parameter or `new.fwd`.
    keeps_args: bool,
    /// The register a generator or async function keeps its generator object in.
    generator: Option<u16>,
    /// Instructions a debugger breaks at.
    armed: Box<[Cell<bool>]>,
    /// The instructions with their handlers (direct threading), and one more for the end.
    steps: Box<[interp::Step]>,
    /// The first `Return`.
    first_return: Option<usize>,
    /// How many registers a frame has.
    registers: usize,
    /// Every instruction with a common case names only registers and places the code has.
    #[cfg(not(tail_calls))]
    fits: bool,
    /// The mode the handlers are for: an executor sets its own before it interprets the code
    /// ([`ExecutionData::set_mode`]).
    mode: Cell<interp::Mode>,
}

impl ExecutionData {
    #[cold]
    fn new(code: &j8bytecode::Code) -> Self {
        let (mut properties, mut globals, mut types, mut loops) = (0u32, 0u32, 0u32, 0u32);
        let next = |count: &mut u32| {
            let i = *count;
            *count += 1;
            i
        };
        let feedback = code
            .insns
            .iter()
            .map(|w| match w.op() {
                Some(Op::GetNamed | Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::CallNamed | Op::GetPrivate | Op::SetPrivate | Op::DefinePrivate | Op::HasPrivate) => {
                    next(&mut properties)
                }
                Some(Op::LoadGlobal | Op::LoadGlobalTypeof | Op::StoreGlobal | Op::StoreGlobalSloppy | Op::CallGlobal) => next(&mut globals),
                Some(op) => match op.spec().feedback() {
                    FeedbackKind::TypeHistory | FeedbackKind::Element => next(&mut types),
                    FeedbackKind::LoopCounter => next(&mut loops),
                    _ => NO_IC,
                },
                None => NO_IC,
            })
            .collect();
        let calls = code
            .insns
            .iter()
            .enumerate()
            .filter(|(_, w)| matches!(w.op(), Some(Op::Call | Op::CallNamed | Op::CallGlobal | Op::CallSpread | Op::Construct)))
            .map(|(pc, _)| (u32::try_from(pc).unwrap_or(u32::MAX), ic::CallIc::default()))
            .collect();
        let keeps_args = code.insns.iter().any(|w| matches!(w.op(), Some(Op::NewMappedArguments | Op::NewUnmappedArguments | Op::NewRestParameter | Op::ConstructForward)));
        let registers = Self::registers(code);
        // What an executor without a tier or a debugger runs
        let mode = interp::Mode { record: false, quick: true };
        let generator = code.insns.iter().take(4).find(|w| w.op() == Some(Op::LoadNewTarget)).map(|w| w.d());
        Self {
            feedback,
            ics: (0..properties).map(|_| ic::Ic::default()).collect(),
            globals: (0..globals).map(|_| ic::GlobalIc::default()).collect(),
            types: (0..types).map(|_| ic::TypeHistory::default()).collect(),
            loops: (0..loops).map(|_| Cell::new(0)).collect(),
            calls,
            literals: code.constants.iter().map(|_| Cell::new(None)).collect(),
            keeps_args,
            generator,
            armed: code.insns.iter().map(|_| Cell::new(false)).collect(),
            steps: interp::Step::all(code, registers, mode),
            first_return: code.insns.iter().position(|w| w.op() == Some(Op::Return)),
            #[cfg(not(tail_calls))]
            fits: interp::Step::fit(code, registers),
            registers,
            mode: Cell::new(mode),
        }
    }

    /// The bytes of its tables.
    fn bytes(&self) -> usize {
        let feedback = size_of_val(&*self.feedback) + size_of_val(&*self.ics) + size_of_val(&*self.globals) + size_of_val(&*self.types) + size_of_val(&*self.loops) + size_of_val(&*self.calls);
        feedback + size_of_val(&*self.literals) + size_of_val(&*self.armed) + size_of_val(&*self.steps)
    }

    /// The registers of a frame of `code`: at least the callee, the receiver and the parameters.
    fn registers(code: &j8bytecode::Code) -> usize {
        usize::from(code.registers).max(2 + usize::from(code.params))
    }

    /// From now on the instructions run by the handlers for `mode`.
    #[inline]
    fn set_mode(&self, mode: interp::Mode) {
        if self.mode.get() != mode {
            self.mode.set(mode);
            interp::Step::set_mode(&self.steps, self.registers, mode);
        }
    }

    /// Has every instruction record again what it sees.
    fn relearn(&self) {
        self.types.iter().for_each(ic::TypeHistory::unsettle);
        interp::Step::set_mode(&self.steps, self.registers, self.mode.get());
    }

    /// The step at `at`, which is below `steps.len()`; the others can be reached from it.
    #[inline]
    fn step(&self, at: usize) -> *const interp::Step {
        self.steps.as_ptr().wrapping_add(at)
    }

    #[inline]
    fn is_armed(&self, at: usize) -> bool {
        self.armed.get(at).is_some_and(Cell::get)
    }

    #[inline]
    fn property_ic(&self, pc: usize) -> &ic::Ic {
        &self.ics[self.feedback[pc] as usize]
    }

    #[inline]
    fn global_ic(&self, pc: usize) -> &ic::GlobalIc {
        &self.globals[self.feedback[pc] as usize]
    }

    /// The type history of the arithmetic, compare or keyed instruction `pc`.
    #[inline]
    fn type_history(&self, pc: usize) -> &ic::TypeHistory {
        &self.types[self.feedback[pc] as usize]
    }

    /// The back-edge counter of the loop instruction `pc`.
    #[inline]
    fn loop_counter(&self, pc: usize) -> &Cell<u32> {
        &self.loops[self.feedback[pc] as usize]
    }

    /// The call feedback of the call instruction `pc`.
    fn call_ic(&self, pc: usize) -> Option<&ic::CallIc> {
        let pc = u32::try_from(pc).ok()?;
        self.calls.binary_search_by_key(&pc, |(at, _)| *at).ok().map(|i| &self.calls[i].1)
    }
}

#[repr(C)]
struct Loaded {
    info: FunctionInfo,
    base: u32,
    id: FuncId,
    /// The realm it runs in, whoever calls it.
    realm: u32,
    /// Set by the first call of a function that was put off.
    body: OnceCell<Body>,
    prepared: OnceCell<ExecutionData>,
    function_shape: Cell<Option<ShapeKey>>,
    prototype_shape: Cell<Option<ShapeKey>>,
    this: Cell<usize>,
    unit: Cell<Option<Code>>,
    constructs: bool,
    class_constructor: bool,
    derived: bool,
    generator: bool,
    asynchronous: bool,
    no_prototype: bool,
    wraps_this: bool,
    instance_size: Cell<u8>,
    /// The `prototype` load of `new`, made on the first construction: most functions are never constructed.
    prototype: OnceCell<Box<ic::Ic>>,
    /// The strings of its string constants, made the first time one is loaded.
    strings: OnceCell<ConstantStringsKey>,
    /// Calls since the tier last looked at the function.
    calls: Cell<u32>,
    /// The tier's word (see `JitFunction::tier_word`).
    tier: Cell<u32>,
    /// Shapes and code the tier's code for the function relies on.
    jit_shapes: RefCell<Vec<ShapeKey>>,
    jit_codes: RefCell<Vec<Code>>,
    /// What the function takes outside the heap counts in its use: a script can make functions without end.
    charge: RefCell<ExternalCharge>,
    /// Its code is in `body`.
    func: j8bytecode::Function,
    later: Option<Arc<Deferred>>,
}

/// What of a function is known once it is compiled.
struct Body {
    code: j8bytecode::Code,
    shapes: Box<[(usize, ShapeId, u32)]>,
    scope: Option<ShapeId>,
    extension: bool,
    /// Its function constants count from here.
    functions: u32,
    /// Those of a function that was put off.
    unit: Option<Code>,
}

impl Body {
    fn new(code: j8bytecode::Code, scope: Option<&ScopeInfo>, table: &SegVec<ContextShape>, functions: u32, unit: Option<Code>) -> Self {
        let shapes = code
            .constants
            .iter()
            .enumerate()
            .filter_map(|(index, c)| {
                let Constant::Scope(info) = c else { return None };
                let shape = Loaded::shape(info);
                let slots = u32::try_from(shape.names.len()).expect("fewer than 2^32 slots");
                let id = ShapeId(u32::try_from(table.push(shape)).expect("fewer than 2^32 context shapes"));
                Some((index, id, slots))
            })
            .collect();
        let extension = scope.is_some_and(|s| s.has_extension);
        let scope = scope.map(|s| Loaded::add_shape(table, s));
        Self { code, shapes, scope, extension, functions, unit }
    }
}

impl Loaded {
    /// Of a function that has run, or is about to: see `Executor::ready`.
    #[inline]
    fn body(&self) -> &Body {
        self.body.get().expect("a compiled function")
    }

    /// What holds the strings of its string constants.
    fn constant_strings(&self, a: &Scope<'_, '_>) -> ConstantStringsKey {
        *self.strings.get_or_init(|| ConstantStrings::alloc(a.mc, self.body().code.constants.len()))
    }

    fn script(&self) -> Option<&source::Script> {
        self.unit.get().map(|u| &*unsafe { u.get::<Unit>() }.script)
    }

    /// None when it was put off: that is only done without a debugger.
    fn statements(&self) -> &[j8bytecode::SourcePosition] {
        self.body.get().map_or(&[], |b| b.code.statements())
    }

    fn note_instance(&self, o: JsObject<'_>) {
        self.instance_size.set(u8::try_from(o.props().len()).unwrap_or(u8::MAX));
    }

    fn code(&self) -> Code {
        unsafe { Code::from_id(self.this.get()) }
    }

    fn new(base: u32, id: FuncId, realm: u32, func: j8bytecode::Function, body: Option<Body>, later: Option<Arc<Deferred>>, charge: ExternalCharge) -> Self {
        let k = func.kind;
        use FunctionKind as F;
        let generator = matches!(
            k,
            F::GeneratorFunction | F::AsyncGeneratorFunction | F::ConciseGeneratorMethod | F::StaticConciseGeneratorMethod | F::AsyncConciseGeneratorMethod | F::StaticAsyncConciseGeneratorMethod
        );
        let asynchronous = matches!(
            k,
            F::AsyncFunction
                | F::AsyncArrowFunction
                | F::AsyncConciseMethod
                | F::StaticAsyncConciseMethod
                | F::AsyncGeneratorFunction
                | F::AsyncConciseGeneratorMethod
                | F::StaticAsyncConciseGeneratorMethod
        );
        let class_constructor = matches!(k, F::BaseConstructor | F::DerivedConstructor | F::DefaultBaseConstructor | F::DefaultDerivedConstructor);
        let derived = matches!(k, F::DerivedConstructor | F::DefaultDerivedConstructor);
        let normal = matches!(k, F::NormalFunction);
        Self {
            base,
            id,
            realm,
            prepared: OnceCell::new(),
            info: FunctionInfo { name: SmallStr::from(&*func.name), length: func.length },
            function_shape: Cell::new(None),
            prototype_shape: Cell::new(None),
            this: Cell::new(0),
            unit: Cell::new(None),
            body: body.map_or_else(OnceCell::new, OnceCell::from),
            later,
            constructs: !generator && !asynchronous && (normal || matches!(k, F::BaseConstructor | F::DefaultBaseConstructor)),
            class_constructor,
            derived,
            generator,
            asynchronous,
            no_prototype: !normal && !generator,
            wraps_this: !func.strict && !matches!(k, F::ArrowFunction | F::AsyncArrowFunction),
            instance_size: Cell::new(0),
            prototype: OnceCell::new(),
            strings: OnceCell::new(),
            calls: Cell::new(0),
            tier: Cell::new(0),
            jit_shapes: RefCell::new(Vec::new()),
            jit_codes: RefCell::new(Vec::new()),
            charge: RefCell::new(charge),
            func,
        }
    }

    #[cold]
    fn prepare(&self) -> ExecutionData {
        let data = ExecutionData::new(&self.body().code);
        self.charge.borrow_mut().grow(data.bytes());
        data
    }

    #[inline]
    fn prepared(&self) -> &ExecutionData {
        self.prepared.get_or_init(|| self.prepare())
    }

    #[inline]
    fn scope_shape(&self, k: usize) -> Option<(ShapeId, u32)> {
        let shapes = &self.body().shapes;
        let found = shapes.binary_search_by_key(&k, |&(key, _, _)| key).ok()?;
        let (_, shape, slots) = shapes[found];
        Some((shape, slots))
    }

    #[inline]
    fn block_context<'scope>(&self, a: &Scope<'scope, '_>, k: usize, parent: Option<JsEnv<'scope>>) -> Value<'scope> {
        let (shape, n) = self.scope_shape(k).map_or((None, 0), |(s, n)| (Some(s), n as usize));
        Value::context(Env::context(n, Value::Undefined, parent, shape, None).alloc(a.mc))
    }

    fn add_shape(table: &SegVec<ContextShape>, s: &ScopeInfo) -> ShapeId {
        ShapeId(u32::try_from(table.push(Self::shape(s))).expect("fewer than 2^32 context shapes"))
    }

    fn shape(s: &ScopeInfo) -> ContextShape {
        let kind = match s.scope_type {
            Some(ScopeType::FunctionScope) | None => ContextKind::Function,
            Some(ScopeType::CatchScope) => ContextKind::Catch,
            Some(ScopeType::WithScope) => ContextKind::With,
            Some(ScopeType::ScriptScope) => ContextKind::Script,
            Some(ScopeType::EvalScope) => ContextKind::Eval,
            Some(ScopeType::ModuleScope) => ContextKind::Module,
            Some(_) => ContextKind::Block,
        };
        let names = s
            .variables
            .iter()
            .map(|v| ContextName {
                name: (&*v.name).into(),
                constant: v.mode == j8bytecode::VariableMode::Const,
                lexical: matches!(v.mode, j8bytecode::VariableMode::Let | j8bytecode::VariableMode::Const) && v.role != j8bytecode::VariableRole::FunctionName,
                parameter: match v.role {
                    j8bytecode::VariableRole::Parameter(p) => Some(p),
                    _ => None,
                },
                function_name: v.role == j8bytecode::VariableRole::FunctionName,
            })
            .collect();
        ContextShape { kind, names }
    }
}

/// A running function. Its registers are `regs[base..top]`: `r0` the callee, `r1` the receiver, then the parameters,
/// locals and temporaries. A call's window is the caller's topmost live registers, so the callee's `base` is the
/// window's first register (Discussion #153, 5b).
#[derive(Clone, Copy, Collect)]
struct Frame {
    func: FuncId,
    loaded: LoadedRef,
    /// The next instruction.
    pc: usize,
    /// The instruction running.
    insn: usize,
    base: usize,
    top: usize,
    /// The caller's register the result goes to, `NO_RESULT` for the bottom frame and for a setter.
    ret: usize,
    /// The frame's header in `State::side`: new.target (the generator object when resumed), the constructed `this`
    /// (the hole when not constructing), then the arguments when the function keeps them.
    side: usize,
    argc: usize,
    construct: bool,
}

#[derive(Clone, Copy, Collect)]
struct LoadedRef(Code);

impl From<&Loaded> for LoadedRef {
    fn from(l: &Loaded) -> Self {
        Self(l.code())
    }
}

impl LoadedRef {
    unsafe fn get<'e>(self) -> &'e Loaded {
        unsafe { self.0.get() }
    }
}

j8framework::paragc::brand!(LoadedBrand = for<'heap, 'scope> Loaded);

// SAFETY: `Loaded` is only mutated or lazily prepared on its owning isolate thread;
// cross-thread `Sync` access happens only while execution is paused at a GC safepoint for tracing/relocation.
unsafe impl Send for Loaded {}

unsafe impl Sync for Loaded {}

unsafe impl j8framework::Trace for Loaded {
    fn trace(&self, t: &mut j8framework::Tracer<'_>) {
        if let Some(prepared) = self.prepared.get() {
            prepared.ics.iter().for_each(|ic| ic.trace_keys(t));
            prepared.globals.iter().for_each(|ic| ic.trace_keys(t));
            prepared.literals.iter().filter_map(Cell::get).for_each(|k| k.trace(t));
        }
        if let Some(strings) = self.strings.get() {
            strings.trace(t);
        }
        if let Some(prototype) = self.prototype.get() {
            prototype.trace_keys(t);
        }
        let cells = [&self.function_shape, &self.prototype_shape].into_iter();
        cells.filter_map(Cell::get).for_each(|k| k.trace(t));
        if let Some(u) = self.unit.get() {
            u.trace(t);
        }
        if let Some(u) = self.body.get().and_then(|b| b.unit) {
            u.trace(t);
        }
        self.jit_shapes.borrow().iter().for_each(|k| k.trace(t));
        self.jit_codes.borrow().iter().for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut j8framework::Tracer<'_>) {
        self.trace(t);
    }
}

struct Unit {
    codes: Box<[Code]>,
    /// The realm it was loaded in lives as long as any of its functions.
    realm: Code,
    script: Arc<source::Script>,
}

unsafe impl j8framework::Trace for Unit {
    fn trace(&self, t: &mut j8framework::Tracer<'_>) {
        self.codes.iter().chain([&self.realm]).for_each(|c| c.trace(t));
    }

    fn relocate(&mut self, t: &mut j8framework::Tracer<'_>) {
        self.trace(t);
    }
}

impl Frame {
    const NEW_TARGET: usize = 0;
    const THIS: usize = 1;
    const ARGS: usize = 2;

    fn new_target<'scope>(&self, side: &[Value<'scope>]) -> Value<'scope> {
        side[self.side + Self::NEW_TARGET]
    }

    fn constructed<'scope>(&self, side: &[Value<'scope>]) -> Value<'scope> {
        side[self.side + Self::THIS]
    }

    fn args<'scope>(&self, side: &[Value<'scope>]) -> Vec<Value<'scope>> {
        side.get(self.side + Self::ARGS..).unwrap_or(&[]).to_vec()
    }

    /// The closure running: `r0` until the function overwrites it, so read it before.
    fn closure<'scope>(&self, regs: &[Value<'scope>]) -> Value<'scope> {
        regs[self.base]
    }
}

/// Makes `regs` undefined. Most frames have few registers, for which the library's fill, which a loop of plain writes
/// is compiled to, takes longer than the call it is for.
#[inline]
fn clear(regs: &mut [Value<'_>]) {
    const FEW: usize = 24;
    if regs.len() > FEW {
        return regs.fill(Value::Undefined);
    }
    for r in regs {
        // SAFETY: a valid place, and `Value` needs no drop
        unsafe { core::ptr::write_volatile(r, Value::Undefined) };
    }
}

/// Makes `regs` longer, `top` registers in all.
#[inline]
fn grow(regs: &mut Vec<Value<'_>>, top: usize) {
    let had = regs.len();
    if regs.capacity() < top {
        return regs.resize(top, Value::Undefined);
    }
    for r in &mut regs.spare_capacity_mut()[..top - had] {
        // SAFETY: a valid place
        unsafe { core::ptr::write_volatile(r, core::mem::MaybeUninit::new(Value::Undefined)) };
    }
    // SAFETY: they are written
    unsafe { regs.set_len(top) };
}

#[derive(Collect, Default)]
#[collect(no_drop)]
struct State<'scope> {
    regs: Vec<Value<'scope>>,
    /// The frames' headers: see `Frame::side`.
    side: Vec<Value<'scope>>,
    frames: Vec<Frame>,
    message: Value<'scope>,
    outer: usize,
}

impl<'scope> State<'scope> {
    #[inline]
    fn level(&self) -> usize {
        self.outer + self.frames.len()
    }

    #[inline]
    fn f(&self) -> &Frame {
        self.frames.last().expect("a running frame")
    }

    #[inline]
    fn f_mut(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("a running frame")
    }

    /// The running frame's registers. They move when `regs` grows.
    #[inline]
    fn window(&mut self) -> *mut Value<'scope> {
        let base = self.f().base;
        self.regs.as_mut_ptr().wrapping_add(base)
    }

    /// Pops the running frame; false when it was the bottom one.
    #[inline]
    fn pop_frame(&mut self) -> Option<Frame> {
        let done = self.frames.pop()?;
        self.side.truncate(done.side);
        let top = self.frames.last()?.top;
        if self.regs.len() < top {
            grow(&mut self.regs, top);
        } else {
            self.regs.truncate(top);
        }
        if let Some(window) = self.regs.get_mut(done.base..) {
            clear(window);
        }
        Some(done)
    }

    /// What a call came to goes to `ret`, and for a setter, whose result nobody asks for, nowhere.
    #[inline]
    fn put(&mut self, ret: usize, v: Value<'scope>) {
        if let Some(r) = self.regs.get_mut(ret) {
            *r = v;
        }
    }

    fn returned(&mut self, v: Value<'scope>) -> Flow<'scope> {
        match self.pop_frame() {
            Some(done) => {
                self.put(done.ret, v);
                Flow::Switched
            }
            None => Flow::Done(Outcome::Return(v)),
        }
    }
}

enum Outcome<'scope> {
    Return(Value<'scope>),
    Paused(Box<State<'scope>>),
}

impl<'scope> Outcome<'scope> {
    fn returned(self) -> Value<'scope> {
        match self {
            Outcome::Return(v) => v,
            Outcome::Paused(_) => unreachable!("only the outermost execution pauses"),
        }
    }
}

#[derive(Clone, Copy)]
enum Opening<'scope> {
    Call,
    Construct(Value<'scope>),
    Resume(JsObject<'scope>),
}

#[derive(Clone, Copy)]
enum Args<'a, 'scope> {
    Values(&'a [Value<'scope>]),
    Regs { first: usize, count: usize },
}

impl<'a, 'scope> Args<'a, 'scope> {
    fn slice(self, regs: &'a [Value<'scope>]) -> &'a [Value<'scope>] {
        match self {
            Args::Values(v) => v,
            Args::Regs { first, count } => &regs[first..first + count],
        }
    }

    fn len(self) -> usize {
        match self {
            Args::Values(v) => v.len(),
            Args::Regs { count, .. } => count,
        }
    }

    fn get(self, regs: &[Value<'scope>], i: usize) -> Value<'scope> {
        match self {
            Args::Values(v) => v.get(i).copied().unwrap_or_default(),
            Args::Regs { first, count } if i < count => regs[first + i],
            Args::Regs { .. } => Value::Undefined,
        }
    }
}

enum CallStep<'scope> {
    Closure(Closure<'scope>),
    Resolver,
    Proxy,
    NativeClosure(j8framework::ClosureFn, u32),
    Native(j8framework::Native),
    Forward(j8framework::Native),
    Bound(Value<'scope>, Value<'scope>, Vec<Value<'scope>>),
}

enum Argv<'a, 'scope> {
    Same(Args<'a, 'scope>),
    Owned(Vec<Value<'scope>>),
}

impl<'scope> Argv<'_, 'scope> {
    fn slice<'r>(&'r self, regs: &'r [Value<'scope>]) -> &'r [Value<'scope>] {
        match self {
            Argv::Same(args) => args.slice(regs),
            Argv::Owned(v) => v,
        }
    }

    fn args(&self) -> Args<'_, 'scope> {
        match self {
            Argv::Same(a) => *a,
            Argv::Owned(v) => Args::Values(v),
        }
    }
}

enum Callee<'a, 'scope> {
    Closure { closure: Closure<'scope>, callee: Value<'scope>, this: Value<'scope>, args: Argv<'a, 'scope> },
    Done(Value<'scope>),
}

enum Resumed<'scope> {
    Step(Step<'scope>),
    Frame(State<'scope>, usize),
}

/// Who asks for a construction.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Constructs {
    /// The instruction that runs in the interpreter.
    Code,
    /// Rust code, or machine code, that uses nothing it had once it is done.
    Safe,
    /// Rust code that keeps values.
    Raw,
}

enum Prepared<'scope> {
    Frame(Frame),
    Done(Value<'scope>),
}

/// What an execution may still run, in bytecode instructions.
struct Budget<'s> {
    /// What is left until the next check; below zero when more ran, which the next grant pays first.
    tick: isize,
    /// What was granted so far: less `tick`, it is what was used.
    granted: isize,
    /// What is left to grant.
    left: Option<usize>,
    /// What the meter was told was used.
    opened: usize,
    stop: &'s j8framework::Termination,
    terminated: bool,
    interrupted: bool,
    /// The execution pauses for what it cannot serve: who called it takes its frames over (`Entry::call`).
    lent: bool,
}

impl<'s> Budget<'s> {
    fn new(stop: &'s j8framework::Termination, left: Option<usize>) -> Self {
        Self { tick: 0, granted: 0, left, opened: 0, stop, terminated: false, interrupted: false, lent: false }
    }

    fn remaining(&self) -> Option<usize> {
        self.left.map(|l| l + usize::try_from(self.tick).unwrap_or(0))
    }

    /// What ran and no budget has paid for.
    fn unpaid(&self) -> usize {
        usize::try_from(if self.left.is_some() { -self.tick } else { self.granted - self.tick }).unwrap_or(0)
    }

    fn charge(&mut self, n: usize) {
        self.tick = self.tick.saturating_sub_unsigned(n);
    }

    fn refill(&mut self) -> bool {
        if self.stop.is_set() {
            self.terminated = self.stop.observe();
            self.interrupted = !self.terminated;
            return true;
        }
        self.grant()
    }

    /// Take the next steps from the budget whatever the stop flags say; true when none are left.
    fn grant(&mut self) -> bool {
        if self.tick > 0 {
            return false;
        }
        let mut take = CHECK_STEPS.saturating_add(self.tick.unsigned_abs());
        if let Some(l) = &mut self.left {
            take = take.min(*l);
            *l -= take;
        }
        self.tick = self.tick.saturating_add_unsigned(take);
        self.granted = self.granted.saturating_add_unsigned(take);
        self.tick <= 0
    }

    /// Check the stop flags at the next poll instead of after the steps left in this slice, when a collection or a
    /// termination waits (`is_urgent`): a native call that made a big buffer may have made a collection due, and the
    /// next allocation may need it. The steps left go back to the budget.
    #[inline]
    fn poll_soon(&mut self) -> bool {
        if !self.stop.is_urgent() {
            return false;
        }
        if let Ok(unused) = usize::try_from(self.tick) {
            if let Some(l) = &mut self.left {
                *l += unused;
            }
            self.granted -= self.tick;
            self.tick = 0;
        }
        true
    }

    /// Whether the execution may run on without a check.
    #[inline]
    fn runs_on(&self) -> bool {
        self.tick > 0 && !self.interrupted
    }

    #[inline]
    fn spent(&mut self) -> bool {
        self.tick <= 0 && self.refill()
    }
}

struct Running {
    state: NonNull<()>,
    /// The realm to go back to, and its number.
    realm: Code,
    number: u32,
    outer: Option<NonNull<Running>>,
}

#[derive(Default)]
struct Active(Cell<Option<NonNull<Running>>>);

unsafe impl Send for Active {}

/// Machine code that runs ([`Executor::jit_running`]).
struct Machine {
    context: NonNull<()>,
    /// Whether its outermost function is that of the innermost frame of `caller`.
    entered: bool,
    /// The innermost interpreter that runs around it.
    caller: Option<NonNull<Running>>,
    outer: Option<NonNull<Machine>>,
}

/// The innermost [`Machine`].
#[derive(Default)]
struct Machines(Cell<Option<NonNull<Machine>>>);

unsafe impl Send for Machines {}

/// A function that runs, and the instruction it is at.
#[derive(Clone, Copy)]
struct RunsAt<'e> {
    loaded: &'e Loaded,
    at: usize,
    construct: bool,
    /// That of the interpreter.
    frame: Option<NonNull<Frame>>,
}

/// The frames of each piece of machine code that one context runs, innermost last.
type Pieces<'scope> = Vec<Vec<jit::DeoptFrame<'scope>>>;

/// Machine code that waits for what it called, all of whose frames the tier knows ([`Executor::jit_waits`]).
struct Waiting<'scope> {
    context: NonNull<()>,
    /// The frames to go on with once a collection ran, as for [`jit::DeoptFrame`]s of each piece of machine code, innermost last.
    frames: NonNull<Pieces<'scope>>,
    outer: Option<NonNull<()>>,
}

/// The innermost [`Waiting`].
#[derive(Default)]
struct Waits(Cell<Option<NonNull<()>>>);

unsafe impl Send for Waits {}

impl Executor<'_> {
    pub(crate) fn is_running(&self) -> bool {
        self.active.0.get().is_some()
    }
}

#[derive(Default)]
pub struct Executor<'p> {
    code: SegVec<(j8framework::Weak<'p, LoadedBrand>, Code)>,
    depth: Cell<usize>,
    /// What ran outside the budget of the running execution (machine code, the executions native functions start) and
    /// is still to be charged to it.
    owed: Cell<usize>,
    module_of: RefCell<alloc::collections::BTreeMap<u32, u32>>,
    script_files: RefCell<alloc::collections::BTreeMap<u32, alloc::string::String>>,
    cache: Option<Arc<CodeCache>>,
    context_shapes: SegVec<ContextShape>,
    with_shape: Cell<Option<ShapeId>>,
    spare_frames: RefCell<Vec<Vec<Frame>>>,
    active: Active,
    machines: Machines,
    interrupts: interrupt::Interrupts<'p>,
    debug: Option<Box<debug::Debug<'p>>>,
    /// How many pieces of Rust or machine code may hold values a collection would not see.
    raw: Cell<usize>,
    waits: Waits,
    deferred: Cell<bool>,
    safe_next: Cell<bool>,
    collectible: Cell<bool>,
    resolving: Cell<bool>,
    /// Whether an error is made for a call that cannot read what it calls.
    reading: Cell<bool>,
    kept_words: words::Kept,
    roots: RefCell<Option<j8framework::ScopeGlobal<'p, RootsBrand>>>,
    tier: Option<Box<dyn Tier + Send>>,
    /// Whether functions of JavaScript go to the tier: their machine code has one realm's pointers in it, so not once a second realm of an agent has code.
    tiering: Cell<bool>,
    /// The tier's threshold.
    warm: u32,
    meter: Option<meter::Metering<'p>>,
}

#[derive(Collect)]
#[collect(no_drop)]
struct RootCells<'scope>(Box<[j8framework::ValueCell<'scope>]>);

j8framework::paragc::brand!(RootsBrand = for<'heap, 'scope> RootCells<'scope>);

#[derive(Collect)]
#[collect(no_drop)]
struct FrameCodes(Box<[Code]>);

j8framework::paragc::brand!(FrameCodesBrand = for<'heap, 'scope> FrameCodes);

const MIN_ROOT_CELLS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Halt {
    Go,
    Pause,
    Collected,
}

struct RawFrame<'e> {
    raw: &'e Cell<usize>,
    deferred: &'e Cell<bool>,
    stop: &'e j8framework::Termination,
}

impl Drop for RawFrame<'_> {
    fn drop(&mut self) {
        let left = self.raw.get() - 1;
        self.raw.set(left);
        // Only code that nothing else is raw around can leave for the collection: asked for any deeper, it would stop each call there in vain
        if left <= 1 && self.deferred.take() {
            self.stop.request_collect();
        }
    }
}

const _: () = {
    const fn send<T: Send>() {}
    send::<Executor<'_>>();
};

enum Flow<'scope> {
    /// The next instruction of the same frame.
    Next,
    /// Another frame runs, and nothing else happened: a call or a return.
    Switched,
    /// Back to [`Executor::run`]: something may wait to be served, or the code may have moved.
    Frame,
    /// The budget ran out: pause the execution.
    Pause,
    Done(Outcome<'scope>),
}

impl Executor<'_> {
    #[must_use]
    pub fn with_tier(mut self, tier: impl Tier + Send + 'static) -> Self {
        self.warm = tier.threshold();
        self.tier = Some(Box::new(tier));
        self.tiering.set(true);
        self
    }

    /// The executor that runs a native.
    pub(crate) fn running<'x>(invoke: &'x dyn Invoke<'_>) -> Option<&'x Executor<'x>> {
        let e = invoke.find(TypeId::of::<ExecutorBrand>())?;
        // SAFETY: only `Executor::find` knows the brand and gives the executor, borrowed for `'x`; what it holds outlives that.
        Some(unsafe { e.cast().as_ref() })
    }

    pub(crate) fn tier(&self) -> Option<&dyn Tier> {
        self.tier.as_deref().filter(|_| self.tiering.get() && !self.watched()).map(|t| t as &dyn Tier)
    }

    /// The tier for WebAssembly, whose machine code has nothing of a realm in it.
    pub(crate) fn wasm_tier(&self) -> Option<&dyn Tier> {
        self.tier.as_deref().map(|t| t as &dyn Tier)
    }

    #[must_use]
    pub fn with_cache(mut self, cache: Arc<CodeCache>) -> Self {
        self.cache = Some(cache);
        self
    }

    fn within(a: &Scope<'_, '_>, level: usize) -> Result<usize, Error> {
        if level >= STACK_LIMIT {
            return Err(a.throw(ErrorKind::Range, "Maximum call stack size exceeded"));
        }
        Ok(level)
    }

    fn deeper(&self, a: &Scope<'_, '_>) -> Result<usize, Error> {
        Self::within(a, self.depth.get() + 1)
    }

    pub fn at_depth(&self, level: usize) -> Depth<'_> {
        Depth { cell: &self.depth, saved: self.depth.replace(level) }
    }

    fn deep<R>(&self, level: usize, f: impl FnOnce() -> R) -> R {
        let _depth = self.at_depth(level);
        f()
    }

    fn native_at<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, level: usize, new_target: Value<'scope>, f: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> R {
        self.native_in(a, level, new_target, false, f)
    }

    /// Run a native; `collectible` when who calls it, like the interpreter's dispatch, keeps nothing in Rust past the call, so that the native may collect
    /// from inside (see [`Invoke::collect`]).
    fn native_in<'scope, 'x, R>(&self, a: &mut Scope<'scope, 'x>, level: usize, new_target: Value<'scope>, collectible: bool, f: impl FnOnce(&mut Scope<'scope, 'x>) -> R) -> R {
        let _depth = self.at_depth(level);
        let outer = core::mem::replace(&mut a.new_target, new_target);
        a.handles.push(outer);
        let r = self.collectible_while(collectible, || f(a));
        a.new_target = a.handles.pop().unwrap_or_default();
        r
    }

    fn collectible_while<R>(&self, collectible: bool, f: impl FnOnce() -> R) -> R {
        let was = self.collectible.replace(collectible);
        let r = f();
        self.collectible.set(was);
        r
    }

    /// Loads code into the running realm.
    pub fn load(&self, a: &Scope<'_, '_>, unit: CodeUnit, text: Arc<str>) -> FuncId {
        self.load_program(a, unit.into(), text)
    }

    pub(crate) fn load_program(&self, a: &Scope<'_, '_>, code: Program, text: Arc<str>) -> FuncId {
        if a.realm() != a.context.agent.first_realm {
            self.tiering.set(false);
        }
        let base = self.next_function();
        // The first is there as long as any of them, and so is the text
        let held = text.len();
        let script = Arc::new(source::Script::new(text));
        self.load_unit(a, base, base, (a.realm(), a.context.handle()), code.unit.functions, code.later, script, held);
        FuncId(base + CodeUnit::MAIN)
    }

    fn next_function(&self) -> u32 {
        u32::try_from(self.code.len()).expect("fewer than 2^32 functions")
    }

    /// Loads `functions`, whose function constants count from `first`, for the script at `base`. The first of them answers for `held` bytes too.
    #[expect(clippy::too_many_arguments, reason = "the parts of a unit")]
    fn load_unit(
        &self,
        a: &Scope<'_, '_>,
        base: u32,
        first: u32,
        (realm, context): (u32, Code),
        functions: impl IntoIterator<Item = j8bytecode::Function>,
        later: Vec<Arc<Deferred>>,
        script: Arc<source::Script>,
        mut held: usize,
    ) -> Code {
        let m = a.mc.gc_scope();
        let mut codes = Vec::new();
        let mut later = later.into_iter().peekable();
        for mut func in functions {
            let id = FuncId(self.next_function());
            let put_off = later.next_if(|d| first + d.index == id.0);
            let body = put_off.is_none().then(|| Body::new(core::mem::take(&mut func.code), func.scope.as_ref(), &self.context_shapes, first, None));
            let charge = m.charge_held(core::mem::take(&mut held) + body.as_ref().map_or(0, |b| b.code.bytes()));
            let h = m.alloc_handle(Loaded::new(base, id, realm, func, body, put_off, charge));
            h.this.set(h.id());
            codes.push(Code::new(h));
            self.code.push((a.mc.weak::<LoadedBrand>(h.get()), Code::new(h)));
        }
        let unit = Code::new(m.alloc_handle(Unit { codes: codes.clone().into_boxed_slice(), realm: context, script }));
        for c in &codes {
            unsafe { c.get::<Loaded>() }.unit.set(Some(unit));
        }
        unit
    }

    /// Makes the code of a function that was put off, before a frame of it is opened.
    #[inline]
    fn ready(&self, a: &Scope<'_, '_>, l: &Loaded) -> Result<(), Error> {
        if l.body.get().is_some() { Ok(()) } else { self.make(a, l) }
    }

    #[cold]
    #[inline(never)]
    fn make(&self, a: &Scope<'_, '_>, l: &Loaded) -> Result<(), Error> {
        let unit: &Unit = unsafe { l.unit.get().expect("a loaded function's unit").get() };
        let later = l.later.as_ref().expect("a function without code was put off");
        let Program { unit: made, later } = later.compile(unit.script.whole(), &self.referrer(a, l), &l.func.name).map_err(|e| match e {
            // A script may catch it now that it runs
            Error::Unsupported(m) => a.throw(ErrorKind::Syntax, &m),
            e => a.raise(e),
        })?;
        let mut functions = made.functions.into_iter();
        let own = functions.next().expect("the function itself");
        // It is the first of those its constants count, and keeps the number it has
        let first = self.next_function() - 1;
        let inner = (functions.len() > 0).then(|| self.load_unit(a, l.base, first, (l.realm, unit.realm), functions, later, Arc::clone(&unit.script), 0));
        l.charge.borrow_mut().grow(own.code.bytes());
        let body = Body::new(own.code, own.scope.as_ref(), &self.context_shapes, first, inner);
        assert!(l.body.set(body).is_ok(), "a function is made once");
        Ok(())
    }

    fn context_shape(&self, id: ShapeId) -> &ContextShape {
        self.context_shapes.get(id.0 as usize).expect("shape ids come from load")
    }

    #[inline]
    fn code(&self, c: &Closure<'_>) -> &Loaded {
        match c.code {
            Some(code) => unsafe { code.get() },
            None => self.function(c.func),
        }
    }

    pub fn live_functions(&self) -> usize {
        self.code.iter().filter(|(w, _)| !w.is_cleared()).count()
    }

    fn function(&self, f: FuncId) -> &Loaded {
        self.live_function(f).expect("the code of a live function")
    }

    fn live_function(&self, f: FuncId) -> Option<&Loaded> {
        let (weak, code) = self.code.get(f.0 as usize)?;
        (!weak.is_cleared()).then(|| unsafe { code.get() })
    }

    /// Opens a frame for `closure` at `base`: `r0` the callee, `r1` the receiver, the parameters from `r2`. The
    /// arguments may already be in place (`Args::Regs` from `base + 2`); otherwise they are copied there.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    #[inline]
    fn open<'scope>(
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        loaded: &Loaded,
        closure: Closure<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        how: Opening<'scope>,
        base: usize,
        ret: usize,
    ) -> Frame {
        a.profiler.enter(closure.func);
        let code = &loaded.body().code;
        let receiver = match this.kind() {
            _ if !loaded.wraps_this => this,
            // `OrdinaryCallBindThis` takes both from the callee's realm
            ValueKind::Undefined | ValueKind::Null => Value::Object(a.realm_or_running(loaded.realm).global),
            ValueKind::Object(_) | ValueKind::Uninit => this,
            prim => a.in_realm(loaded.realm, |a| a.to_object(Value::from(prim))).map_or(Value::from(prim), Value::Object),
        };
        let argc = args.len();
        let side = st.side.len();
        let (new_target, constructed) = match how {
            Opening::Call => (Value::Undefined, Value::Uninit),
            Opening::Construct(nt) => (nt, this),
            Opening::Resume(co) => (co.into(), Value::Uninit),
        };
        st.side.extend_from_slice(&[new_target, constructed]);
        if loaded.prepared().keeps_args {
            for i in 0..argc {
                let v = args.get(&st.regs, i);
                st.side.push(v);
            }
        }
        let params = usize::from(code.params);
        let top = base + ExecutionData::registers(code);
        let passed = argc.min(params);
        let had = st.regs.len();
        if had < top {
            grow(&mut st.regs, top);
        }
        // Before the rest is written or cut off: the arguments may be in it
        match args {
            Args::Values(v) => st.regs[base + 2..base + 2 + passed].copy_from_slice(&v[..passed]),
            Args::Regs { first, .. } if first == base + 2 => {}
            Args::Regs { first, .. } => st.regs.copy_within(first..first + passed, base + 2),
        }
        st.regs.truncate(top);
        st.regs[base] = callee;
        st.regs[base + 1] = receiver;
        if let Some(stale) = st.regs.get_mut(base + 2 + passed..had.min(top)) {
            clear(stale);
        }
        Frame { func: closure.func, loaded: LoadedRef::from(loaded), pc: 0, insn: 0, base, top, ret, side, argc, construct: matches!(how, Opening::Construct(_)) }
    }

    fn env_index(slot: u16) -> usize {
        usize::from(slot).saturating_sub(Context::MIN_SLOTS as usize)
    }

    /// `regs` are of the frame that calls; a native caller has none.
    fn resolve<'a, 'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        regs: &[Value<'scope>],
        mut callee: Value<'scope>,
        mut this: Value<'scope>,
        args: Args<'a, 'scope>,
        level: usize,
    ) -> Result<Callee<'a, 'scope>, Error> {
        let mut args = Argv::Same(args);
        let mut here = !regs.is_empty();
        while let ValueKind::Object(o) = callee.kind() {
            let step = if let Some(c) = o.closure() {
                CallStep::Closure(c)
            } else if let Some(n) = o.native() {
                if n.forward == j8framework::Forward::No { CallStep::Native(n) } else { CallStep::Forward(n) }
            } else {
                match &o.borrow().kind {
                    ObjectKind::Function(c) => CallStep::Closure(*c),
                    ObjectKind::Resolver { .. } => CallStep::Resolver,
                    ObjectKind::Proxy(p) if p.callable => CallStep::Proxy,
                    ObjectKind::NativeClosure(c) => CallStep::NativeClosure(c.f, c.realm),
                    ObjectKind::Native(n) if n.forward != j8framework::Forward::No => CallStep::Forward(*n),
                    ObjectKind::Native(n) => CallStep::Native(*n),
                    ObjectKind::Bound(b) => CallStep::Bound(b.target, b.this, b.args.clone()),
                    _ => break,
                }
            };
            if let CallStep::Forward(n) = step
                && let mut rest = args.slice(regs).iter().copied()
                && let target = if n.forward == j8framework::Forward::ReflectApply { rest.next().unwrap_or_default() } else { this }
                && a.is_callable(target)
            {
                this = rest.next().unwrap_or_default();
                let list = match n.forward {
                    j8framework::Forward::ReflectApply => a.in_realm(n.realm, |a| a.list_from_array_like(rest.next().unwrap_or_default()))?,
                    j8framework::Forward::Apply => match rest.next().unwrap_or_default().kind() {
                        ValueKind::Undefined | ValueKind::Null => Vec::new(),
                        list => a.in_realm(n.realm, |a| a.list_from_array_like(Value::from(list)))?,
                    },
                    _ => rest.collect(),
                };
                (callee, args) = (target, Argv::Owned(list));
                here = false;
                continue;
            }
            let r = match step {
                CallStep::Closure(c) => {
                    let loaded = self.code(&c);
                    if loaded.class_constructor {
                        let message = alloc::format!("Class constructor {} cannot be invoked without 'new'", j8framework::HiddenSurrogates::shown(&loaded.func.name));
                        return Err(a.in_realm(loaded.realm, |a| a.throw(ErrorKind::Type, &message)));
                    }
                    return Ok(Callee::Closure { closure: c, callee, this, args });
                }
                CallStep::Resolver => self.deep(level, || a.run_resolver(o, args.slice(regs).first().copied().unwrap_or_default())),
                CallStep::Proxy => self.deep(level, || a.proxy_call(o, this, args.slice(regs))),
                CallStep::NativeClosure(f, realm) => a.in_realm(realm, |a| self.native_at(a, level, Value::Undefined, |a| f(a, o, this, args.slice(regs)))),
                CallStep::Native(n) | CallStep::Forward(n) => a.in_realm(n.realm, |a| self.native_at(a, level, Value::Undefined, |a| (n.f)(a, this, args.slice(regs)))),
                CallStep::Bound(target, bound_this, mut bound_args) => {
                    bound_args.extend_from_slice(args.slice(regs));
                    (callee, this, args) = (target, bound_this, Argv::Owned(bound_args));
                    continue;
                }
            };
            return r.map(Callee::Done);
        }
        Err(self.not_called(a, callee, here))
    }

    fn construct_closure<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, f: j8framework::ClosureFn, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let proto = a.proto_from_ctor(new_target, |c| c.closure_proto(f))?;
        let this: Value<'scope> = ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into();
        let mut held = [this, core::mem::replace(&mut a.new_target, new_target)];
        let r = a.keeping(&mut held, |a| f(a, o, this, args));
        let [this, outer] = held;
        a.new_target = outer;
        let v = r?;
        Ok(if v.as_object().is_some() { v } else { this })
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of a construction, and who asks for it")]
    fn prepare<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        mut callee: Value<'scope>,
        mut args: Vec<Value<'scope>>,
        mut new_target: Value<'scope>,
        level: usize,
        base: usize,
        ret: usize,
        by: Constructs,
    ) -> Result<Prepared<'scope>, Error> {
        while let ValueKind::Object(o) = callee.kind() {
            let step = match &o.borrow().kind {
                ObjectKind::Function(c) => CallStep::Closure(*c),
                ObjectKind::Native(n) if n.constructor => CallStep::Native(*n),
                ObjectKind::NativeClosure(c) if c.constructor => CallStep::NativeClosure(c.f, c.realm),
                ObjectKind::Bound(b) => CallStep::Bound(b.target, b.this, b.args.clone()),
                ObjectKind::Proxy(p) if p.constructor => CallStep::Proxy,
                _ => break,
            };
            return match step {
                CallStep::Closure(closure) => {
                    let loaded = self.code(&closure);
                    if !(loaded.constructs || loaded.class_constructor) {
                        break;
                    }
                    self.ready(a, loaded)?;
                    let this = if loaded.derived { Value::Uninit } else { Value::Object(Self::create_this(a, loaded, new_target)?) };
                    Ok(Prepared::Frame(Self::open(a, st, loaded, closure, callee, this, Args::Values(&args), Opening::Construct(new_target), base, ret)))
                }
                CallStep::Native(n) => {
                    let r = a.in_realm(n.realm, |a| self.native_in(a, level, new_target, by != Constructs::Raw, |a| (n.f)(a, Value::Undefined, &args)));
                    let Some(obj) = (r?).as_object() else { unreachable!("built-in constructors return objects") };
                    Ok(Prepared::Done(obj.into()))
                }
                CallStep::NativeClosure(f, realm) => {
                    let construct = |a: &mut Scope<'scope, '_>| self.collectible_while(by != Constructs::Raw, || Self::construct_closure(a, o, f, &args, new_target));
                    self.deep(level, || a.in_realm(realm, construct)).map(Prepared::Done)
                }
                CallStep::Proxy => self.deep(level, || a.proxy_construct(o, &args, new_target)).map(Prepared::Done),
                CallStep::Bound(target, _, mut bound_args) => {
                    if matches!(new_target.kind(), ValueKind::Object(t) if ScopeLocal::ptr_eq(t, o)) {
                        new_target = target;
                    }
                    bound_args.extend(args);
                    (callee, args) = (target, bound_args);
                    continue;
                }
                CallStep::Resolver | CallStep::Forward(_) => unreachable!("not built for construction"),
            };
        }
        Err(self.not_constructed(a, callee, by == Constructs::Code))
    }

    fn create_this<'scope>(a: &mut Scope<'scope, '_>, ctor: &Loaded, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = match new_target.kind() {
            ValueKind::Object(o) => {
                let prototype = ctor.prototype.get_or_init(Box::default);
                match prototype.get(o) {
                    Some(v) => v,
                    None => {
                        let v = a.get_named(new_target, "prototype")?;
                        prototype.fill_get(a.mc, o, "prototype");
                        v
                    }
                }
            }
            _ => a.get_named(new_target, "prototype")?,
        };
        let proto = match (proto.as_object(), new_target.as_object()) {
            (Some(p), _) => p,
            (None, Some(ctor)) => a.realm_or_running(a.function_realm(ctor)?).object_proto,
            (None, None) => a.context.object_proto,
        };
        Ok(ObjectData::ordinary(a.mc, Some(proto), usize::from(ctor.instance_size.get())))
    }

    /// What a constructing frame returns for `v`: an object, or the constructed `this`. In a derived constructor `v` is a `this` that is still uninitialized,
    /// or what `return` was given.
    fn constructed<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, loaded: &Loaded, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let f = st.f();
        if !f.construct || v.as_object().is_some() {
            return Ok(v);
        }
        if loaded.derived {
            // `[[Construct]]` checks it once the callee's context is gone: the error is of the caller's realm
            let caller = st.frames.iter().rev().nth(1).map(|f| unsafe { f.loaded.get() }.realm);
            if let Some(realm) = caller.or_else(|| self.active.0.get().map(|r| unsafe { r.as_ref() }.number)) {
                a.switch_realm(realm);
            }
            return Err(match v.kind() {
                ValueKind::Uninit => a.throw(ErrorKind::Reference, MUST_CALL_SUPER),
                _ => a.throw(ErrorKind::Type, "Derived constructors may only return object or undefined"),
            });
        }
        let this = f.constructed(&st.side);
        if let Some(o) = this.as_object() {
            loaded.note_instance(o);
        }
        Ok(this)
    }

    #[inline]
    fn create_closure<'scope>(&self, a: &Scope<'scope, '_>, loaded: &Loaded, k: usize, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        let Some(Constant::Function(n)) = loaded.body().code.constants.get(k) else { unreachable!("a function constant") };
        self.function_object(a, Closure::new(FuncId(loaded.body().functions + n), env))
    }

    fn function_object<'scope>(&self, a: &Scope<'scope, '_>, mut closure: Closure<'scope>) -> JsObject<'scope> {
        let loaded = self.function(closure.func);
        closure.code = Some(loaded.code());
        let func = &loaded.func;
        let proto = match (loaded.generator, loaded.asynchronous) {
            (true, true) => a.context.async_generator_function_proto,
            (true, false) => a.context.generator_function_proto,
            (false, true) => a.context.async_function_proto,
            (false, false) => a.context.function_proto,
        };
        let fo = ObjectData { kind: ObjectKind::Function(closure), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc);
        let length = Value::Number(f64::from(func.length));
        let name = Value::lazy(Lazy::FunctionName);
        let prototype = if loaded.generator {
            let base = if loaded.asynchronous { a.context.async_generator_proto } else { a.context.generator_proto };
            Some((ObjectData { proto: Some(base), ..ObjectData::default() }.alloc(a.mc), true))
        } else if !loaded.no_prototype && !loaded.asynchronous {
            let p = a.object();
            match loaded.prototype_shape.get() {
                Some(shape) => p.fill(a.mc, unsafe { shape.handle() }, [Slot::Data(fo.into())]),
                None => p.define(a.mc, "constructor", Property::hidden(fo.into())),
            }
            Self::remember_shape(&loaded.prototype_shape, p, 1);
            Some((p, !loaded.class_constructor))
        } else {
            None
        };
        match loaded.function_shape.get() {
            Some(shape) => fo.fill(a.mc, unsafe { shape.handle() }, [Slot::Data(length), Slot::Data(name)].into_iter().chain(prototype.map(|(p, _)| Slot::Data(p.into())))),
            None => {
                let prop = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: false, configurable: true };
                fo.define(a.mc, "length", prop(length));
                fo.define(a.mc, "name", prop(name));
                if let Some((p, writable)) = prototype {
                    fo.define(a.mc, "prototype", Property { slot: Slot::Data(p.into()), enumerable: false, writable, configurable: false });
                }
            }
        }
        Self::remember_shape(&loaded.function_shape, fo, 2 + usize::from(prototype.is_some()));
        fo
    }

    fn object_literal<'scope>(a: &Scope<'scope, '_>, loaded: &Loaded, k: usize) -> JsObject<'scope> {
        let Some(Constant::Object(b)) = loaded.body().code.constants.get(k) else { unreachable!("an object boilerplate") };
        let ob = a.object_with(b.properties.len());
        let cache = &loaded.prepared().literals[k];
        let value = |v: &Option<LiteralValue>| v.as_ref().map_or(Value::Undefined, |v| Self::literal(a, v));
        match cache.get() {
            Some(shape) => {
                ob.fill(a.mc, unsafe { shape.handle() }, b.properties.iter().map(|(_, v)| Slot::Data(value(v))));
                return ob;
            }
            None => {
                for (key, v) in &b.properties {
                    ob.define(a.mc, key, Property::data(value(v)));
                }
            }
        }
        Self::remember_shape(cache, ob, b.properties.len());
        ob
    }

    fn regexp_literal<'scope>(a: &mut Scope<'scope, '_>, loaded: &Loaded, pattern: usize, bits: u16) -> Result<Value<'scope>, Error> {
        let k = pattern;
        let lone = match loaded.body().code.constants.get(k) {
            Some(Constant::Utf16(u)) => Some(u.as_ref()),
            _ => None,
        };
        match (a.context.regexp_literal.get().0, lone) {
            (Some(literal), None) => literal(a, Self::name_at(loaded, pattern), bits),
            (_, lone) => {
                let mut flags = [0u8; REGEXP_FLAGS.len()];
                let mut n = 0;
                for (c, b) in REGEXP_FLAGS {
                    if bits & b != 0
                        && let Some(f) = flags.get_mut(n)
                    {
                        *f = c;
                        n += 1;
                    }
                }
                let flags = core::str::from_utf8(flags.get(..n).unwrap_or_default()).unwrap_or_default();
                let p = match lone {
                    Some(u) => a.string_units(u),
                    None => a.string(Self::name_at(loaded, pattern)),
                };
                let fl = a.string(flags);
                a.call(a.context.regexp_ctor.into(), Value::Undefined, &[p.into(), fl.into()])
            }
        }
    }

    fn remember_shape(cache: &Cell<Option<ShapeKey>>, o: JsObject<'_>, n: usize) {
        if cache.get().is_some() {
            return;
        }
        cache.set(o.get().props().shape().filter(|s| s.len() == n).map(ShapeKey::from));
    }

    fn script_slot<'scope>(&self, a: &Scope<'scope, '_>, name: &str) -> Option<(JsEnv<'scope>, usize, Mutability)> {
        let scope = a.context.script_scope.get();
        let Slot::Data(env) = scope.props().slot(scope.position(name)?) else { return None };
        let env = env.as_context()?;
        let (i, n) = self.context_shape(env.shape?).slot(name)?;
        Some((env, i, Mutability::from(n)))
    }

    /// An error of the call that runs, made by `f`, which cannot read what it calls: it is placed where that is read.
    #[cold]
    fn unread<T>(&self, f: impl FnOnce() -> T) -> T {
        self.reading.set(true);
        let made = f();
        self.reading.set(false);
        made
    }

    /// `obj.name` of a call.
    fn called_named<'scope>(&self, a: &mut Scope<'scope, '_>, ic: &ic::Ic, obj: Value<'scope>, name: &str) -> Result<Value<'scope>, Error> {
        if obj.is_nullish() { self.unread(|| a.get_named(obj, name)) } else { Self::get_named(a, ic, obj, name) }
    }

    #[cold]
    fn uninitialized(a: &Scope<'_, '_>, name: &str) -> Error {
        a.throw(ErrorKind::Reference, &alloc::format!("Cannot access '{name}' before initialization"))
    }

    fn global_load<'scope>(&self, a: &mut Scope<'scope, '_>, cache: &ic::GlobalIc, name: &str, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        if name == SCRIPT_THIS {
            return Ok(Value::Object(a.context.global));
        }
        let (scope, global) = (a.context.script_scope, a.context.global);
        if let Some(v) = cache.get(scope, global) {
            return Ok(v);
        }
        cache.note_run();
        if let Some((e, i, mutability)) = self.script_slot(a, name) {
            let v = e.load(i);
            if matches!(v.kind(), ValueKind::Uninit) {
                return Err(self.unread(|| Self::uninitialized(a, name)));
            }
            cache.fill(a.mc, scope, global, name, Some((i, mutability == Mutability::Mutable)));
            return Ok(v);
        }
        let g = Value::Object(global);
        if let Some(getter) = cache.getter(scope, global) {
            return a.call_safe(getter.into(), g, &[]);
        }
        if !a.has_property(g, name)? {
            if inside_typeof {
                return Ok(Value::Undefined);
            }
            return Err(self.unread(|| a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined"))));
        }
        let v = a.get_named_safe(g, name)?;
        cache.fill(a.mc, a.context.script_scope, a.context.global, name, None);
        Ok(v)
    }

    /// The value of the global `name` when it can be read without running code of the script, and stays what it is until it is stored: what an
    /// accessor gives, and what the global object only inherits, is none of that.
    fn global_peek<'scope>(&self, a: &Scope<'scope, '_>, cache: &ic::GlobalIc, name: &str) -> Option<Value<'scope>> {
        let (scope, global) = (a.context.script_scope, a.context.global);
        if name == SCRIPT_THIS {
            return Some(global.into());
        }
        if let Some(v) = cache.get(scope, global) {
            return Some(v);
        }
        let (v, binding) = match self.script_slot(a, name) {
            Some((e, i, mutability)) => (e.load(i), Some((i, mutability == Mutability::Mutable))),
            None => (global.get().own(a.mc, name)?, None),
        };
        if matches!(v.kind(), ValueKind::Uninit) {
            return None;
        }
        cache.fill(a.mc, scope, global, name, binding);
        Some(v)
    }

    fn global_store<'scope>(&self, a: &mut Scope<'scope, '_>, cache: &ic::GlobalIc, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        let (scope, global) = (a.context.script_scope, a.context.global);
        if cache.set(a.mc, scope, global, v) {
            return Ok(());
        }
        cache.note_run();
        if let Some((e, i, mutability)) = self.script_slot(a, name) {
            if matches!(e.load(i).kind(), ValueKind::Uninit) {
                return Err(Self::uninitialized(a, name));
            }
            if mutability != Mutability::Mutable {
                return Err(a.throw(ErrorKind::Type, "Assignment to constant variable."));
            }
            Env::set(e, a.mc, i, v);
            cache.fill(a.mc, scope, global, name, Some((i, true)));
            return Ok(());
        }
        let g = Value::Object(global);
        if strict && !a.has_property(g, name)? {
            return Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined")));
        }
        a.put_named(g, name, v, strict)?;
        cache.fill(a.mc, scope, global, name, None);
        Ok(())
    }

    fn lookup<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str) -> Result<Found<'scope>, Error> {
        if matches!(name, "this" | "new.target" | ".eval_home" | ".this_function" | ".eval_brand" | ".eval_fields") {
            return Ok(self.lexical_slot(env, name));
        }
        let mut e = env;
        while let Some(c) = e {
            if let Some(ext) = c.extension {
                let with = c.shape.is_some_and(|s| self.context_shape(s).kind == ContextKind::With);
                let has = if with { a.has_property(Value::Object(ext), name)? } else { ext.get_own(a.mc, name).is_some() };
                if has && !(with && Self::unscopable(a, ext, name)?) {
                    return Ok(if with { Found::With(ext) } else { Found::Object(ext) });
                }
            }
            if let Some(shape) = c.shape.map(|s| self.context_shape(s)) {
                if let Some((i, n)) = shape.slot(name) {
                    return Ok(Found::Slot(c, i, Mutability::from(n)));
                }
                if shape.kind == ContextKind::Module
                    && let Some(module) = a.modules().iter().find(|m| ScopeLocal::ptr_eq(m.env, c))
                    && let Some(index) = module.info.imports.iter().position(|entry| *entry.local == *name)
                {
                    return Ok(Found::Import(module.imports[index]));
                }
            }
            e = c.parent;
        }
        if let Some((e, i, constant)) = self.script_slot(a, name) {
            return Ok(Found::Slot(e, i, constant));
        }
        let g = Value::Object(a.context.global);
        if a.has_property(g, name)? {
            return Ok(Found::Object(a.context.global));
        }
        Ok(Found::Nothing)
    }

    fn lexical_slot<'scope>(&self, mut env: Option<JsEnv<'scope>>, name: &str) -> Found<'scope> {
        while let Some(c) = env {
            if let Some((i, n)) = c.shape.and_then(|s| self.context_shape(s).slot(name)) {
                return Found::Slot(c, i, Mutability::from(n));
            }
            env = c.parent;
        }
        Found::Nothing
    }

    fn unscopable<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>, name: &str) -> Result<bool, Error> {
        let u = a.get_symbol(Value::Object(o), a.context.symbols.unscopables, Value::Object(o))?;
        if u.as_object().is_none() {
            return Ok(false);
        }
        let blocked = a.get_named(u, name)?;
        Ok(a.to_boolean(blocked))
    }

    fn lookup_load<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        let found = self.lookup(a, env, name)?;
        Self::load_found(a, found, name, inside_typeof)
    }

    fn load_found<'scope>(a: &mut Scope<'scope, '_>, found: Found<'scope>, name: &str, inside_typeof: bool) -> Result<Value<'scope>, Error> {
        match found {
            Found::Slot(c, i, _) => {
                let v = c.load(i);
                if matches!(v.kind(), ValueKind::Uninit) { Err(Self::uninitialized(a, name)) } else { Ok(v) }
            }
            Found::Import(binding) => a.binding_value(binding, name),
            Found::Object(o) | Found::With(o) => a.get_named(Value::Object(o), name),
            Found::Nothing if name == "this" => Ok(Value::Object(a.context.global)),
            Found::Nothing if inside_typeof => Ok(Value::Undefined),
            Found::Nothing => Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined"))),
        }
    }

    fn lookup_for_call<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str) -> Result<(Value<'scope>, Value<'scope>), Error> {
        match self.lookup(a, env, name)? {
            Found::With(o) => Ok((a.get_named(Value::Object(o), name)?, Value::Object(o))),
            found => Ok((Self::load_found(a, found, name, false)?, Value::Undefined)),
        }
    }

    fn lookup_store<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, v: Value<'scope>, strict: bool) -> Result<(), Error> {
        match self.lookup(a, env, name)? {
            Found::Slot(c, i, mutability) => {
                if matches!(c.load(i).kind(), ValueKind::Uninit) {
                    return Err(Self::uninitialized(a, name));
                }
                match mutability {
                    Mutability::Const => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
                    Mutability::FunctionName if strict => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
                    Mutability::FunctionName => Ok(()),
                    Mutability::Mutable => {
                        Env::set(c, a.mc, i, v);
                        Ok(())
                    }
                }
            }
            Found::Import(_) => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            Found::Object(o) | Found::With(o) => a.put_named(Value::Object(o), name, v, strict),
            Found::Nothing if strict => Err(a.throw(ErrorKind::Reference, &alloc::format!("{name} is not defined"))),
            Found::Nothing => a.put_named(Value::Object(a.context.global), name, v, false),
        }
    }

    fn declaration_context<'scope>(&self, env: Option<JsEnv<'scope>>) -> Option<JsEnv<'scope>> {
        let mut e = env;
        while let Some(c) = e {
            match c.shape.map(|s| self.context_shape(s).kind) {
                Some(ContextKind::Catch | ContextKind::With | ContextKind::Block) => e = c.parent,
                _ => break,
            }
        }
        e
    }

    fn var_scope<'scope>(&self, a: &Scope<'scope, '_>, env: Option<JsEnv<'scope>>) -> JsObject<'scope> {
        let mut e = env;
        while let Some(c) = e {
            if let (Some(ext), Some(ContextKind::Function)) = (c.extension, c.shape.map(|s| self.context_shape(s).kind)) {
                return ext;
            }
            e = c.parent;
        }
        a.context.global
    }

    /// What keeps an eval from declaring `name`, if anything does: the caller knows whether that is an error.
    fn eval_conflict<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, kind: EvalDeclaration) -> Option<(ErrorKind, String)> {
        let mut e = env;
        while let Some(c) = e {
            if let Some(s) = c.shape.map(|s| self.context_shape(s)) {
                if s.slot(name).is_some_and(|(_, n)| n.lexical) {
                    return Some((ErrorKind::Syntax, alloc::format!("Identifier '{name}' has already been declared")));
                }
                if s.kind == ContextKind::Function && c.extension.is_some() {
                    return None;
                }
            }
            e = c.parent;
        }
        let target = self.var_scope(a, env);
        if !ScopeLocal::ptr_eq(target, a.context.global) {
            return None;
        }
        if self.script_slot(a, name).is_some() {
            return Some((ErrorKind::Syntax, alloc::format!("Identifier '{name}' has already been declared")));
        }
        let (existing, extensible) = {
            let g = target.borrow();
            (g.object().get_own(a.mc, name), !g.object().non_extensible())
        };
        match (existing, kind) {
            (None, _) if !extensible => Some((ErrorKind::Type, alloc::format!("Cannot declare global {name}: the global object is not extensible"))),
            (Some(p), EvalDeclaration::Function) if !p.configurable && (!p.writable || !p.enumerable || !matches!(p.slot, Slot::Data(_))) => {
                Some((ErrorKind::Type, alloc::format!("Cannot redefine property: {name}")))
            }
            _ => None,
        }
    }

    /// Nothing is in its way: [`Self::eval_conflict`] was asked.
    fn declare_eval<'scope>(&self, a: &mut Scope<'scope, '_>, env: Option<JsEnv<'scope>>, name: &str, value: Option<Value<'scope>>) -> Result<(), Error> {
        let mut e = env;
        while let Some(c) = e {
            if let Some(s) = c.shape.map(|s| self.context_shape(s))
                && s.kind == ContextKind::Function
                && c.extension.is_some()
            {
                if let Some((i, n)) = s.slot(name)
                    && !(n.lexical || n.function_name)
                {
                    if let Some(v) = value {
                        Env::set(c, a.mc, i, v);
                    }
                    return Ok(());
                }
                break;
            }
            e = c.parent;
        }
        let target = self.var_scope(a, env);
        let existing = target.get_own(a.mc, name);
        match (existing, value) {
            (Some(_), None) => {}
            (Some(p), Some(v)) if !p.configurable => a.put_named(Value::Object(target), name, v, false)?,
            (_, v) => target.define(a.mc, name, Property { slot: Slot::Data(v.unwrap_or_default()), enumerable: true, writable: true, configurable: true }),
        }
        Ok(())
    }

    fn declare_globals<'scope>(&self, a: &mut Scope<'scope, '_>, base: u32, env: Option<JsEnv<'scope>>, decls: &[j8bytecode::GlobalDeclaration]) -> Result<(), Error> {
        for d in decls {
            let name = &*d.name;
            if self.script_slot(a, name).is_some() {
                return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
            }
            let (existing, extensible) = {
                let g = a.context.global.borrow();
                (g.object().get_own(a.mc, name), !g.object().non_extensible())
            };
            match existing {
                Some(p) if d.function.is_some() && !p.configurable && !(p.writable && p.enumerable && matches!(p.slot, Slot::Data(_))) => {
                    return Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot redefine property: {name}")));
                }
                None if !extensible => return Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot declare global {name}: the global object is not extensible"))),
                _ => {}
            }
        }
        let global = a.context.global;
        let mut new = Vec::new();
        for d in decls {
            let name = &*d.name;
            let existing = global.get_own(a.mc, name);
            let value = d.function.map(|n| {
                let closure = Closure::new(FuncId(base + n), env);
                Value::Object(self.function_object(a, closure))
            });
            let fresh = Property { slot: Slot::Data(value.unwrap_or_default()), enumerable: true, writable: true, configurable: false };
            let prop = match (existing, value) {
                (None, _) => {
                    new.push((j8framework::SmallStr::from(name), fresh));
                    continue;
                }
                (Some(_), None) => continue,
                (Some(p), Some(_)) if p.configurable => fresh,
                (Some(p), Some(v)) => Property { slot: Slot::Data(v), ..p },
            };
            global.define(a.mc, name, prop);
        }
        global.extend(a.mc, &new);
        Ok(())
    }

    fn script_context<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<Option<JsEnv<'scope>>, Error> {
        let Some(id) = self.function(main).body().scope else { return Ok(None) };
        let shape = self.context_shape(id);
        if shape.kind != ContextKind::Script {
            return Ok(None);
        }
        for n in &shape.names {
            let name = &*n.name;
            let restricted = a.context.global.get_own(a.mc, name).is_some_and(|p| !p.configurable);
            if self.script_slot(a, name).is_some() || restricted {
                return Err(a.throw(ErrorKind::Syntax, &alloc::format!("Identifier '{name}' has already been declared")));
            }
        }
        let env = Env::context(shape.names.len(), Value::Uninit, None, Some(id), None).alloc(a.mc);
        for n in &shape.names {
            a.context.script_scope.define(a.mc, &n.name, Property::data(Value::context(env)));
        }
        Ok(Some(env))
    }

    fn script_state<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<State<'scope>, Error> {
        let env = self.script_context(a, main)?;
        let this = Value::Object(a.context.global);
        let closure = Closure::new(main, env);
        let callee = Value::Object(self.function_object(a, closure));
        Ok(self.state_for(a, self.function(main), closure, callee, this, Args::Values(&[]), Opening::Call))
    }

    pub fn run_script<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId) -> Result<Value<'scope>, Error> {
        self.run_script_from(a, main, false)
    }

    fn run_script_from<'scope>(&self, a: &mut Scope<'scope, '_>, main: FuncId, safe: bool) -> Result<Value<'scope>, Error> {
        let mut st = self.script_state(a, main)?;
        self.safe_next.set(safe);
        self.execute(a, &mut st, &mut None).map(Outcome::returned)
    }

    /// Finds the handler of an exception thrown by the running instruction: the exception goes into the handler's
    /// register. False when no frame of this execution catches it.
    fn unwind<'scope>(st: &mut State<'scope>, v: Value<'scope>) -> bool {
        loop {
            let Some(f) = st.frames.last_mut() else { return false };
            let loaded = unsafe { f.loaded.get() };
            if let Some(h) = loaded.body().code.handler_at(u32::try_from(f.insn).unwrap_or(u32::MAX)) {
                f.pc = h.handler as usize;
                let r = f.base + usize::try_from(h.context).unwrap_or(0);
                st.regs[r] = v;
                return true;
            }
            if st.pop_frame().is_none() {
                return false;
            }
        }
    }

    /// Runs `st` until it returns, throws or pauses, and takes it: what is left in its place is empty.
    fn execute<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Option<usize>) -> Result<Outcome<'scope>, Error> {
        self.execute_for(a, st, budget, false)
    }

    /// [`Self::execute`]; `lent`: see `Budget::lent`.
    fn execute_for<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Option<usize>, lent: bool) -> Result<Outcome<'scope>, Error> {
        if self.debug.is_some() {
            self.debug_new_code(a);
        }
        st.outer = self.depth.get();
        let _depth = self.at_depth(st.outer);
        let _raw = (budget.is_none() && !self.safe_next.take()).then(|| self.raw_frame(a.stop));
        let running = Running { state: NonNull::from(&*st).cast(), realm: a.context.handle(), number: a.realm(), outer: self.active.0.get() };
        self.active.0.set(Some(NonNull::from(&running)));
        self.debug_entered();
        let mut b = Budget { lent, ..Budget::new(a.stop, *budget) };
        // What the code around a nested execution owes is for that code to pay: each callback of a sort would count it again
        let around = if budget.is_none() { self.owed.take() } else { 0 };
        let open = self.meter.as_ref().map_or(0, |m| m.open().get());
        if let Some(m) = &self.meter {
            m.open().set(open.saturating_add(around));
        }
        let r = loop {
            match self.run(a, st, &mut b) {
                Ok(None | Some(Outcome::Paused(_))) if b.terminated => break Err(Error::Terminated),
                Ok(Some(v)) => break Ok(Some(v)),
                Ok(None) => break Ok(None),
                Err(Error::Exception) => {
                    let reported = self.debug.is_none() || a.mc.rethrown();
                    let v = a.take_exception();
                    if !reported {
                        self.debug_throw(a, v, st.level());
                    }
                    if !Self::unwind(st, v) {
                        break Err(a.rethrow(v));
                    }
                }
                Err(e) => break Err(e),
            }
        };
        self.active.0.set(running.outer);
        a.switch_realm(running.number);
        let r = match r {
            Ok(None) => Ok(Outcome::Paused(Box::new(core::mem::take(st)))),
            r => {
                self.recycle(a, st);
                r.map(|v| v.expect("an outcome"))
            }
        };
        if let Some(m) = &self.meter {
            m.open().set(open);
        }
        self.owe(b.unpaid().saturating_add(around));
        *budget = b.remaining();
        r
    }

    fn run<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, budget: &mut Budget<'_>) -> Result<Option<Outcome<'scope>>, Error> {
        loop {
            if self.halts(a, budget) == Halt::Pause {
                return Ok(None);
            }
            let mut loaded: &Loaded = unsafe { st.f().loaded.get() };
            a.switch_realm(loaded.realm);
            // A collection may move the code: everything below is reloaded after one.
            if self.tiering.get() && st.f().pc == 0 {
                if self.tier_enter(a, st, budget)? {
                    continue;
                }
                loaded = unsafe { st.f().loaded.get() };
            }
            let generation = a.mc.generation();
            let prepared = loaded.prepared();
            prepared.set_mode(self.mode());
            loop {
                let f = st.f_mut();
                let at = f.pc;
                f.insn = at;
                f.pc = at + 1;
                if at >= prepared.steps.len() {
                    return Err(a.throw(ErrorKind::Syntax, "ran past the end of the code"));
                }
                if self.attends(prepared, at) {
                    if prepared.is_armed(at) {
                        self.debug_break(a, st, st.level(), false);
                    }
                    // What ran before this, or the one who debugs, may have changed what the debugger waits for
                    prepared.set_mode(self.mode());
                }
                let regs = st.window();
                let pc = prepared.step(at);
                #[cfg(not(tail_calls))]
                let pc = if prepared.mode.get().quick && prepared.fits {
                    // SAFETY: `at` is a step of the running frame's code
                    let Some(pc) = (unsafe { interp::Step::ahead(self, a, st, loaded, at, budget, regs) }) else { break };
                    pc
                } else {
                    pc
                };
                budget.tick -= 1;
                // SAFETY: as above
                let h = unsafe { (*pc).handler() };
                match h(self, a, st, loaded, prepared, pc, budget, regs)? {
                    Flow::Next if a.mc.generation() == generation => {}
                    Flow::Next | Flow::Switched | Flow::Frame => break,
                    Flow::Pause => return Ok(None),
                    Flow::Done(o) => return Ok(Some(o)),
                }
            }
        }
    }

    /// The handlers this executor runs code by.
    #[inline]
    fn mode(&self) -> interp::Mode {
        interp::Mode { record: self.tiering.get(), quick: !self.watched() }
    }

    /// Whether step `at` is one the debugger has to be asked about, or `prepared` has handlers that are not for what it waits for now.
    #[inline]
    fn attends(&self, prepared: &ExecutionData, at: usize) -> bool {
        self.debug.is_some() && (prepared.is_armed(at) || prepared.mode.get().quick == self.watched())
    }

    /// Notes `n` bytecode instructions, or work worth as many, for the running execution to pay at its next check.
    #[inline]
    pub fn owe(&self, n: usize) {
        self.owed.set(self.owed.get().saturating_add(n));
    }

    /// Whether so much is owed that machine code, which looks only when its own budget is spent, should look now.
    #[inline]
    pub fn owes_much(&self) -> bool {
        self.owed.get() >= CHECK_STEPS
    }

    #[inline]
    fn halts(&self, a: &mut Scope<'_, '_>, budget: &mut Budget<'_>) -> Halt {
        if self.owed.get() == 0 && budget.runs_on() { Halt::Go } else { self.serves(a, budget) }
    }

    #[inline(never)]
    fn serves(&self, a: &mut Scope<'_, '_>, budget: &mut Budget<'_>) -> Halt {
        self.charge_owed(a, budget);
        while budget.interrupted || budget.spent() {
            if !core::mem::take(&mut budget.interrupted) {
                return Halt::Pause;
            }
            self.serve_interrupts(a);
            if budget.lent && a.stop.is_urgent() {
                return Halt::Pause;
            }
            // A collection takes blocks of its own, which under a small threshold makes the next one due at once: run on before serving that one,
            // unless the heap is still over its limit, which stops the code here
            if self.serve_collect(a) && !a.stop.is_terminating() {
                return if budget.grant() { Halt::Pause } else { Halt::Collected };
            }
        }
        Halt::Go
    }

    /// Charges what is owed, and asks the meter when an execution without a slice is due to.
    #[inline]
    fn charge_owed(&self, a: &Scope<'_, '_>, budget: &mut Budget<'_>) {
        budget.charge(self.owed.take());
        if budget.tick <= 0 && budget.left.is_none() {
            self.nested_check(a, budget);
        }
    }

    /// An execution inside another has no slice that ends: its use is compared with the units left as it goes.
    #[cold]
    fn nested_check(&self, a: &Scope<'_, '_>, budget: &mut Budget<'_>) {
        if let Some(m) = &self.meter {
            let used = budget.unpaid();
            m.open().set(m.open().get().saturating_add(used - budget.opened));
            budget.opened = used;
            m.check(a.stop, || a.su_current(), 0, false);
        }
    }

    /// Pays for `n` instructions of code that is on the native stack until it returns, and asks the meter when they were the last.
    pub fn owe_nested(&self, a: &Scope<'_, '_>, n: usize) {
        self.owe(n);
        if let Some(m) = &self.meter {
            m.check(a.stop, || a.su_current(), self.owed.get(), false);
        }
    }

    fn raw_frame<'e>(&'e self, stop: &'e j8framework::Termination) -> RawFrame<'e> {
        self.raw.set(self.raw.get() + 1);
        RawFrame { raw: &self.raw, deferred: &self.deferred, stop }
    }

    fn serve_collect(&self, a: &mut Scope<'_, '_>) -> bool {
        if !a.stop.take_collect() {
            return false;
        }
        if self.raw.get() > 0 || !self.takes_frames(a) {
            self.deferred.set(true);
            a.defer_heap_limit();
            return false;
        }
        self.collect_at_safepoint(a, false)
    }

    fn collect_in_native<'scope>(&self, a: &mut Scope<'scope, '_>, held: &mut [Value<'scope>]) -> bool {
        if !self.collectible.get() || self.raw.get() > 0 || !self.takes_frames(a) {
            return false;
        }
        let mark = a.handles.len();
        a.handles.extend_from_slice(held);
        a.stop.take_collect();
        self.collect_at_safepoint(a, true);
        held.copy_from_slice(&a.handles[mark..mark + held.len()]);
        a.handles.truncate(mark);
        true
    }

    /// Has the tier give the frames of the machine code that waits, which is not gone on with then. False when it does not know them all: nothing is
    /// to be collected.
    fn takes_frames(&self, a: &mut Scope<'_, '_>) -> bool {
        let Some(tier) = self.tier() else { return true };
        let waiting = self.waiting(a);
        // SAFETY: what waits looks at its frames again only when what it runs is over
        let taken = |frames: NonNull<Vec<_>>| unsafe { !frames.as_ref().is_empty() };
        if !waiting.iter().all(|&(context, frames)| taken(frames) || tier.knows(context)) {
            return false;
        }
        for (context, mut frames) in waiting.into_iter().filter(|w| !taken(w.1)) {
            unsafe { *frames.as_mut() = tier.frames(a, context) };
        }
        true
    }

    /// The machine code that waits, innermost first: its context and its frames.
    fn waiting<'scope>(&self, _a: &Scope<'scope, '_>) -> Vec<(NonNull<()>, NonNull<Pieces<'scope>>)> {
        let mut all = Vec::new();
        let mut at = self.waits.0.get();
        while let Some(w) = at {
            // SAFETY: `jit_waits` has it on its stack for as long as it is found here
            let w = unsafe { w.cast::<Waiting<'scope>>().as_ref() };
            at = w.outer;
            all.push((w.context, w.frames));
        }
        all
    }

    fn collect_at_safepoint<'scope>(&self, a: &mut Scope<'scope, '_>, full: bool) -> bool {
        let mut states: Vec<NonNull<State<'scope>>> = Vec::new();
        let mut codes = Vec::new();
        let mut at = self.active.0.get();
        while let Some(running) = at {
            let running = unsafe { running.as_ref() };
            states.push(running.state.cast());
            codes.push(running.realm);
            at = running.outer;
        }
        let pending = a.mc.take_exception();
        let mut values: Vec<Value<'scope>> = Vec::new();
        for st in &states {
            let st = unsafe { st.as_ref() };
            values.extend_from_slice(&st.regs);
            values.extend_from_slice(&st.side);
            values.push(st.message);
        }
        let mut waiting = self.waiting(a);
        for v in waiting.iter_mut().flat_map(|(_, frames)| unsafe { frames.as_mut() }.iter_mut().flatten()).flat_map(jit::DeoptFrame::values) {
            values.push(*v);
        }
        values.extend_from_slice(&a.handles);
        for k in &mut a.kept {
            k.each(&mut |v| values.push(*v));
        }
        values.push(a.new_target);
        values.push(pending.unwrap_or(Value::Undefined));
        values.extend(a.joining().entries().iter().map(|&o| Value::from(o)));
        let context = a.mc.stash::<j8framework::ContextBrand>(a.context);
        codes.extend(states.iter().flat_map(|st| unsafe { st.as_ref() }.frames.iter().map(|f| f.loaded.0)));
        let codes = a.mc.stash::<FrameCodesBrand>(a.mc.alloc(FrameCodes(codes.into())));
        let used = self.hold_roots(a, &values);
        let answers = a.stop.take_reclaim();
        let full = a.stop.take_full_collect() | full | a.heap_limit_pending() | a.forgot_realm() | answers.is_some();
        let collected = if full {
            unsafe { a.mc.collect_full_here() };
            true
        } else {
            unsafe { a.mc.collect_here() }
        };
        let cells = self.root_cells(a);
        let mut back = cells.0.iter().map(j8framework::ValueCell::get);
        for st in &mut states {
            let st = unsafe { st.as_mut() };
            for (r, v) in st.regs.iter_mut().chain(st.side.iter_mut()).zip(&mut back) {
                *r = v;
            }
            st.message = back.next().unwrap_or_default();
        }
        for v in waiting.iter_mut().flat_map(|(_, frames)| unsafe { frames.as_mut() }.iter_mut().flatten()).flat_map(jit::DeoptFrame::values) {
            *v = back.next().unwrap_or_default();
        }
        for h in &mut a.handles {
            *h = back.next().unwrap_or_default();
        }
        for k in &mut a.kept {
            k.each(&mut |v| *v = back.next().unwrap_or_default());
        }
        a.new_target = back.next().unwrap_or_default();
        let thrown = back.next().unwrap_or_default();
        for (o, v) in a.joining().entries().iter_mut().zip(&mut back) {
            *o = v.as_object().expect("an object stays one");
        }
        for c in &cells.0[..used] {
            c.set(a.mc, Value::Undefined);
        }
        if pending.is_some() {
            let _ = a.mc.raise(thrown);
        }
        a.context = a.mc.fetch(&context);
        drop(codes);
        a.recheck_heap_limit();
        if collected {
            a.settle_heap_room(answers.is_some());
        }
        for answer in answers.into_iter().flatten() {
            answer();
        }
        collected
    }

    fn root_cells<'scope>(&self, a: &Scope<'scope, '_>) -> j8framework::ScopeLocal<'scope, RootCells<'scope>> {
        let roots = self.roots.borrow();
        let Some(g) = roots.as_ref() else { unreachable!("cells held before collecting") };
        a.mc.fetch(g)
    }

    fn hold_roots<'scope>(&self, a: &Scope<'scope, '_>, values: &[Value<'scope>]) -> usize {
        let fits = self.roots.borrow().as_ref().is_some_and(|g| a.mc.fetch(g).0.len() >= values.len());
        if !fits {
            let n = values.len().next_power_of_two().max(MIN_ROOT_CELLS);
            let cells = RootCells((0..n).map(|_| j8framework::ValueCell::new(Value::Undefined)).collect());
            *self.roots.borrow_mut() = Some(a.mc.stash::<RootsBrand>(a.mc.alloc(cells)));
        }
        let cells = self.root_cells(a);
        for (c, v) in cells.0.iter().zip(values) {
            c.set(a.mc, *v);
        }
        values.len()
    }

    /// Calls `callee` with the window at `base`; the result goes to `ret`.
    /// After a call that returned without opening a frame (a native, or a tier): when the stop flags are set, the
    /// call may have made a collection due that the next allocation needs, so leave the step loop and poll now.
    #[inline]
    fn served<'scope>(budget: &mut Budget<'_>, r: Result<Flow<'scope>, Error>) -> Result<Flow<'scope>, Error> {
        match r {
            Ok(Flow::Next) if budget.poll_soon() => Ok(Flow::Frame),
            r => r,
        }
    }

    fn call_from<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        base: usize,
        ret: usize,
    ) -> Result<Flow<'scope>, Error> {
        if let Some(o) = callee.as_object() {
            if let Some(closure) = o.closure() {
                let loaded = self.code(&closure);
                if !loaded.class_constructor {
                    Self::within(a, st.level() + 1)?;
                    self.ready(a, loaded)?;
                    let next = Self::open(a, st, loaded, closure, callee, this, args, Opening::Call, base, ret);
                    st.frames.push(next);
                    return Ok(Flow::Switched);
                }
            }
            if let Some(n) = o.native()
                && n.forward == j8framework::Forward::No
                && !a.is_foreign(n.realm)
            {
                return self.native_from(a, st, n, this, args, ret);
            }
        }
        self.other_from(a, st, callee, this, args, base, ret)
    }

    /// [`Self::call_from`] of a native of the running realm. Code recurses through natives (a callback, a getter), so this keeps to a small frame.
    #[inline(never)]
    fn native_from<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, n: j8framework::Native, this: Value<'scope>, args: Args<'_, 'scope>, ret: usize) -> Result<Flow<'scope>, Error> {
        let level = Self::within(a, st.level() + 1)?;
        let v = self.native_at(a, level, Value::Undefined, |a| (n.f)(a, this, args.slice(&st.regs)))?;
        st.put(ret, v);
        Ok(Flow::Next)
    }

    /// [`Self::call_from`] of anything else.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    fn other_from<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        base: usize,
        ret: usize,
    ) -> Result<Flow<'scope>, Error> {
        let level = Self::within(a, st.level() + 1)?;
        match self.resolve(a, &st.regs, callee, this, args, level)? {
            Callee::Closure { closure, callee, this, args } => {
                self.ready(a, self.code(&closure))?;
                let next = Self::open(a, st, self.code(&closure), closure, callee, this, args.args(), Opening::Call, base, ret);
                st.frames.push(next);
                Ok(Flow::Switched)
            }
            Callee::Done(v) => {
                st.put(ret, v);
                Ok(Flow::Next)
            }
        }
    }

    /// Constructs `callee` with the window at `base`; the result goes to `ret`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a construction")]
    fn construct_from<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        st: &mut State<'scope>,
        callee: Value<'scope>,
        args: Args<'_, 'scope>,
        new_target: Value<'scope>,
        base: usize,
        ret: usize,
    ) -> Result<Flow<'scope>, Error> {
        let level = Self::within(a, st.level() + 1)?;
        if let Some(closure) = callee.as_object().and_then(|o| o.closure()) {
            let loaded = self.code(&closure);
            if (loaded.constructs || loaded.class_constructor) && !loaded.derived {
                self.ready(a, loaded)?;
                let this = Self::create_this(a, loaded, new_target)?;
                let next = Self::open(a, st, loaded, closure, callee, this.into(), args, Opening::Construct(new_target), base, ret);
                st.frames.push(next);
                return Ok(Flow::Switched);
            }
        }
        let args = args.slice(&st.regs).to_vec();
        match self.prepare(a, st, callee, args, new_target, level, base, ret, Constructs::Code)? {
            Prepared::Frame(next) => {
                st.frames.push(next);
                Ok(Flow::Switched)
            }
            Prepared::Done(v) => {
                st.regs[ret] = v;
                Ok(Flow::Next)
            }
        }
    }

    fn constant<'scope>(a: &Scope<'scope, '_>, c: &Constant) -> Value<'scope> {
        match c {
            Constant::Number(x) => Value::Number(*x),
            Constant::String(s) => a.string(s).into(),
            Constant::Utf16(u) => a.string_units(u).into(),
            Constant::BigInt(digits) => a.bigint(Scope::parse_bigint(digits).unwrap_or_default()),
            Constant::AsyncIteratorSymbol => a.context.symbols.async_iterator.into(),
            _ => Value::Undefined,
        }
    }

    fn literal<'scope>(a: &Scope<'scope, '_>, v: &LiteralValue) -> Value<'scope> {
        match v {
            LiteralValue::Number(x) => Value::Number(*x),
            LiteralValue::String(s) => a.string(s).into(),
            LiteralValue::Bool(b) => Value::Bool(*b),
            LiteralValue::Null => Value::Null,
            LiteralValue::Undefined | LiteralValue::Hole => Value::Undefined,
        }
    }

    fn name_at(loaded: &Loaded, k: usize) -> &str {
        match loaded.body().code.constants.get(k) {
            Some(Constant::String(s)) => s,
            _ => "",
        }
    }

    /// The `arguments` object of the running frame; a sloppy one aliases the parameters held in `env`.
    fn arguments<'scope>(&self, a: &mut Scope<'scope, '_>, st: &State<'scope>, env: Option<JsEnv<'scope>>, strict: bool) -> Result<Value<'scope>, Error> {
        let f = st.f();
        let args = f.args(&st.side);
        let callee = f.closure(&st.regs);
        let outer = callee.as_object().and_then(|o| o.closure()).and_then(|c| c.env);
        let map = if strict { None } else { self.arguments_map(env, outer, args.len()) };
        let o = ObjectData { kind: ObjectKind::Arguments(map), proto: Some(a.context.object_proto), ..ObjectData::default() }.alloc(a.mc);
        let hidden = |v: Value<'scope>| Property { slot: Slot::Data(v), enumerable: false, writable: true, configurable: true };
        for (i, &v) in args.iter().enumerate() {
            let k = alloc::string::String::from(ryu_js::Buffer::new().format(f64::from(u32::try_from(i).unwrap_or(u32::MAX))));
            o.define(a.mc, &k, Property::data(v));
        }
        let len = f64::from(u32::try_from(args.len()).unwrap_or(u32::MAX));
        let values = a.get_symbol(Value::Object(a.context.array_proto), a.context.symbols.iterator, Value::Undefined)?;
        let mut dd = o.borrow_mut(a.mc);
        o.define(a.mc, "length", hidden(len.into()));
        if strict {
            let thrower = a.context.throw_type_error;
            o.define(a.mc, "callee", Property { slot: Slot::Accessor { get: Some(thrower), set: Some(thrower) }, enumerable: false, writable: false, configurable: false });
        } else {
            o.define(a.mc, "callee", hidden(callee));
        }
        dd.define_symbol(a.context.symbols.iterator, hidden(values));
        drop(dd);
        Ok(o.into())
    }

    fn arguments_map<'scope>(&self, env: Option<JsEnv<'scope>>, outer: Option<JsEnv<'scope>>, count: usize) -> Option<j8framework::ArgumentsMap<'scope>> {
        let env = env.filter(|e| outer.is_none_or(|o| !ScopeLocal::ptr_eq(*e, o)))?;
        let shape = self.context_shape(env.shape?);
        if shape.kind != ContextKind::Function {
            return None;
        }
        let mut slots = alloc::vec![None; count];
        for (k, n) in shape.names.iter().enumerate() {
            if let Some(p) = n.parameter
                && let Some(s) = slots.get_mut(usize::from(p))
            {
                *s = u16::try_from(k).ok();
            }
        }
        slots.iter().any(Option::is_some).then_some(j8framework::ArgumentsMap { env, slots })
    }

    fn define_class<'scope>(a: &mut Scope<'scope, '_>, b: &j8bytecode::ClassBoilerplate, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        use j8bytecode::MemberKind as M;
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        let Some(ctor) = arg(1).as_object() else { unreachable!("a class constructor") };
        let (proto_parent, ctor_parent) = a.class_heritage(arg(2))?;
        ctor.set_proto(a.mc, Some(ctor_parent));
        let proto = ObjectData { proto: proto_parent, ..ObjectData::default() }.alloc(a.mc);
        ctor.define(a.mc, "prototype", Property::fixed(proto.into()));
        proto.define(a.mc, "constructor", Property::hidden(ctor.into()));
        let mut next = 3;
        for m in &b.members {
            let key = match &m.name {
                Some(n) => Value::from(a.name_string(n)),
                None => {
                    next += 1;
                    arg(next - 1)
                }
            };
            if m.kind == M::Field {
                continue;
            }
            let Some(fo) = arg(next).as_object() else { unreachable!("a member function") };
            next += 1;
            let target = if m.statik { ctor } else { proto };
            let prefix = match m.kind {
                M::Getter => Some("get"),
                M::Setter => Some("set"),
                M::Method | M::Field => None,
            };
            if m.name.is_none() {
                a.set_function_name(fo, key, prefix)?;
            }
            match m.kind {
                M::Getter | M::Setter => a.define_accessor_keyed(target, key, fo, m.kind == M::Setter, false)?,
                M::Method | M::Field => a.define_keyed(target, key, Property::hidden(fo.into()))?,
            }
        }
        Ok(proto.into())
    }

    fn coroutine<'scope, T>(co: JsObject<'scope>, read: impl FnOnce(&j8framework::Coroutine<'scope>) -> T) -> T {
        match &co.borrow().kind {
            ObjectKind::Coroutine(c) => read(c),
            _ => unreachable!("a generator object"),
        }
    }

    fn coroutine_mut<'scope, T>(a: &Scope<'scope, '_>, co: JsObject<'scope>, write: impl FnOnce(&mut j8framework::Coroutine<'scope>) -> T) -> T {
        match &mut co.borrow_mut(a.mc).kind {
            ObjectKind::Coroutine(c) => write(c),
            _ => unreachable!("a generator object"),
        }
    }

    fn intrinsic<'scope>(&self, a: &mut Scope<'scope, '_>, i: Intrinsic, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        match i {
            Intrinsic::CopyDataProperties => {
                let Some(t) = arg(0).as_object() else { return Ok(arg(0)) };
                let t = a.copy_data(t, arg(1), &[])?;
                Ok(t.into())
            }
            Intrinsic::CopyDataPropertiesWithExcludedPropertiesOnStack => {
                let src = arg(0);
                if src.is_nullish() {
                    let text = self.taken_apart_text(a, src);
                    return Err(a.throw(ErrorKind::Type, &text));
                }
                let exclude = args.iter().skip(1).map(|&k| a.to_property_key(k)).collect::<Result<Vec<_>, _>>()?;
                let ob = a.object();
                Ok(a.copy_data(ob, src, &exclude)?.into())
            }
            Intrinsic::CreateJSGeneratorObject => {
                let closure = arg(0);
                let asynchronous = closure.as_object().is_some_and(|o| matches!(&o.borrow().kind, ObjectKind::Function(c) if self.function(c.func).asynchronous));
                let proto = match a.get_named(closure, "prototype")?.as_object() {
                    Some(p) => p,
                    None if asynchronous => a.context.async_generator_proto,
                    None => a.context.generator_proto,
                };
                let co = j8framework::Coroutine::new(closure, None, asynchronous);
                Ok(ObjectData { kind: ObjectKind::Coroutine(Box::new(co)), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into())
            }
            Intrinsic::AsyncFunctionEnter => {
                let promise = a.new_promise();
                let co = j8framework::Coroutine::new(arg(0), Some(promise), false);
                Ok(ObjectData { kind: ObjectKind::Coroutine(Box::new(co)), proto: Some(a.context.object_proto), ..ObjectData::default() }.alloc(a.mc).into())
            }
            Intrinsic::AsyncFunctionAwait => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let p = a.promise_resolve(arg(1))?;
                a.perform_then(p, j8framework::Reaction::Await { coroutine: co });
                Ok(Self::coroutine(co, |c| c.promise).map_or(Value::Undefined, Value::Object))
            }
            Intrinsic::AsyncFunctionResolve | Intrinsic::AsyncFunctionReject => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let Some(promise) = Self::coroutine(co, |c| c.promise) else { unreachable!("an async function's promise") };
                if i == Intrinsic::AsyncFunctionResolve {
                    a.resolve_promise(promise, arg(1))?;
                } else {
                    a.reject_promise(promise, arg(1));
                }
                Ok(promise.into())
            }
            Intrinsic::CreateAsyncFromSyncIterator => {
                let iterator = arg(0);
                let next = a.get_named(iterator, "next")?;
                Ok(a.async_from_sync_iterator(j8framework::IterRecord { iterator, next })?.iterator)
            }
            Intrinsic::GeneratorGetResumeMode => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                Ok(Value::Number(Self::coroutine(co, |c| if matches!(c.waiting, j8framework::Waiting::Rethrow) { RESUME_RETHROW } else { f64::from(c.mode) })))
            }
            Intrinsic::AsyncGeneratorAwait | Intrinsic::AsyncGeneratorYieldWithAwait => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let v = arg(1);
                let waiting = if i == Intrinsic::AsyncGeneratorAwait { j8framework::Waiting::Await(v) } else { j8framework::Waiting::Yield(v) };
                Self::coroutine_mut(a, co, |c| c.waiting = waiting);
                Ok(Value::Undefined)
            }
            Intrinsic::AsyncGeneratorResolve | Intrinsic::AsyncGeneratorReject => {
                let Some(co) = arg(0).as_object() else { unreachable!("a generator object") };
                let v = arg(1);
                let settlement = if i == Intrinsic::AsyncGeneratorResolve { j8framework::Settlement::Resolved(v) } else { j8framework::Settlement::Rejected(v) };
                Self::coroutine_mut(a, co, |c| {
                    if !matches!(c.settlement, j8framework::Settlement::Rejected(_)) {
                        c.settlement = settlement;
                    }
                });
                Ok(Value::Undefined)
            }
            Intrinsic::GeneratorYieldResult => Ok(a.iter_result(arg(0), false).into()),
            Intrinsic::GeneratorClose => {
                if let Some(co) = arg(0).as_object() {
                    Self::coroutine_mut(a, co, |c| c.state = j8framework::CoroutineState::Completed);
                }
                Ok(Value::Undefined)
            }
            other @ Intrinsic::GetImportMetaObject => Err(a.throw(ErrorKind::Syntax, &alloc::format!("intrinsic {other:?} is not supported yet"))),
        }
    }

    /// Runtime function `rt`. A function that needs the scope chain gets its context as an argument.
    #[expect(clippy::too_many_lines, reason = "one arm per runtime function")]
    fn runtime<'scope>(&self, a: &mut Scope<'scope, '_>, loaded: &Loaded, rt: Runtime, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let arg = |n: usize| args.get(n).copied().unwrap_or_default();
        let text = |a: &mut Scope<'scope, '_>, v: Value<'scope>| -> Result<alloc::string::String, Error> { Ok(alloc::string::String::from(&**a.to_string(v)?)) };
        if let Some(i) = Self::inline(rt) {
            return if i == Intrinsic::GetImportMetaObject { self.import_meta(a, loaded.base) } else { self.intrinsic(a, i, args) };
        }
        match rt {
            Runtime::DeclareGlobals => {
                let decls = loaded
                    .body()
                    .code
                    .constants
                    .iter()
                    .find_map(|c| match c {
                        Constant::Declarations(d) => Some(d.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let env = arg(1).as_object().and_then(|o| o.closure()).and_then(|c| c.env);
                self.declare_globals(a, loaded.base, env, &decls)?;
                Ok(Value::Undefined)
            }
            Runtime::DeclareEvalVar => {
                let name = text(a, arg(0))?;
                #[expect(clippy::cast_possible_truncation, reason = "a small integer the compiler wrote")]
                let check = arg(1).as_number().and_then(|n| EvalDeclaration::try_from(n as i32).ok());
                let env = arg(2).as_context();
                match check {
                    Some(kind @ (EvalDeclaration::Hoisted | EvalDeclaration::HoistedGlobal)) => {
                        let free = self.eval_conflict(a, env, &name, EvalDeclaration::Function).is_none();
                        if free && kind == EvalDeclaration::Hoisted {
                            self.declare_eval(a, env, &name, None)?;
                        } else if free && a.context.global.get_own(a.mc, &name).is_none() {
                            a.context.global.define(a.mc, &name, Property { slot: Slot::Data(Value::Undefined), enumerable: true, writable: true, configurable: false });
                        }
                        return Ok(free.into());
                    }
                    Some(kind) => {
                        if let Some((kind, message)) = self.eval_conflict(a, env, &name, kind) {
                            return Err(a.throw(kind, &message));
                        }
                    }
                    None => self.declare_eval(a, env, &name, None)?,
                }
                Ok(Value::Undefined)
            }
            Runtime::DeclareEvalFunction => {
                let name = text(a, arg(0))?;
                self.declare_eval(a, arg(2).as_context(), &name, Some(arg(1)))?;
                Ok(Value::Undefined)
            }
            Runtime::ThrowConstAssignError => Err(a.throw(ErrorKind::Type, "Assignment to constant variable.")),
            Runtime::DefineClass => {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a constant pool index")]
                let k = arg(0).as_number().map_or(usize::MAX, |k| k as usize);
                let Some(Constant::Class(b)) = loaded.body().code.constants.get(k) else { unreachable!("a class boilerplate") };
                Self::define_class(a, b, args)
            }
            Runtime::CreatePrivateNameSymbol => {
                let desc = text(a, arg(0))?;
                Ok(Value::Symbol(a.private_name(&desc)))
            }
            Runtime::CreatePrivateBrandSymbol => {
                let class = text(a, arg(0))?;
                let of_instances = a.to_boolean(arg(1));
                Ok(Value::Symbol(a.private_brand(&class, of_instances)))
            }
            Runtime::CreatePrivateAccessors => Ok(ObjectData { kind: ObjectKind::AccessorPair { get: arg(0).as_object(), set: arg(1).as_object() }, ..ObjectData::default() }.alloc(a.mc).into()),
            Runtime::LoadPrivateGetter | Runtime::LoadPrivateSetter => Ok(
                match arg(0).as_object().map(|o| match o.borrow().kind {
                    ObjectKind::AccessorPair { get, set } => {
                        if rt == Runtime::LoadPrivateGetter {
                            get
                        } else {
                            set
                        }
                    }
                    _ => None,
                }) {
                    Some(Some(fo)) => fo.into(),
                    _ => Value::Undefined,
                },
            ),
            Runtime::LoadFromSuper | Runtime::LoadKeyedFromSuper => a.super_get(arg(1), arg(2), arg(0)),
            Runtime::StoreToSuper | Runtime::StoreKeyedToSuper => {
                a.super_set(arg(1), arg(2), arg(3), arg(0), a.to_boolean(arg(4)))?;
                Ok(arg(3))
            }
            Runtime::ThrowUnsupportedSuperError => Err(a.throw(ErrorKind::Reference, "Unsupported reference to 'super'")),
            Runtime::ThrowStaticPrototypeError => Err(a.throw(ErrorKind::Type, "Classes may not have a static property named 'prototype'")),
            Runtime::ThrowTypeError => {
                let m = text(a, arg(0))?;
                Err(a.throw(ErrorKind::Type, &m))
            }
            Runtime::ThrowSymbolAsyncIteratorInvalid => Err(a.throw(ErrorKind::Type, "Result of the Symbol.asyncIterator method is not an object")),
            Runtime::ThrowThrowMethodMissing => Err(a.throw(ErrorKind::Type, "The iterator does not provide a 'throw' method")),
            Runtime::DisposeStack => Ok(a.dispose_stack(false).into()),
            Runtime::DisposeAdd | Runtime::DisposeFailed | Runtime::DisposeNext => {
                let Some(stack) = arg(0).as_object() else { unreachable!("the stack of a scope with `using`") };
                match rt {
                    Runtime::DisposeAdd => {
                        let asynchronous = a.to_boolean(arg(2));
                        a.add_disposable(stack, arg(1), asynchronous)?;
                    }
                    Runtime::DisposeFailed => a.dispose_failed(stack, arg(1)),
                    _ => return Ok(a.dispose_next_safe(stack)?.map_or(Value::Undefined, Value::from)),
                }
                Ok(Value::Undefined)
            }
            Runtime::ThrowIteratorResultNotAnObject => {
                let what = a.describe(arg(0));
                Err(a.throw(ErrorKind::Type, &alloc::format!("Iterator result {what} is not an object")))
            }
            Runtime::ThrowPatternAssignmentNonCoercible => {
                let text = self.taken_apart_text(a, arg(0));
                Err(a.throw(ErrorKind::Type, &text))
            }
            Runtime::ResolvePossiblyDirectEval => {
                let (callee, source) = (arg(0), arg(1));
                let real = matches!(callee.kind(), ValueKind::Object(o) if ScopeLocal::ptr_eq(o, a.context.eval));
                let ValueKind::String(s) = source.kind() else { return Ok(callee) };
                if !real {
                    return Ok(callee);
                }
                let (caller, strict) = crate::compiler::EvalCaller::decode(arg(3).as_number());
                let src = s.source_text();
                let parameters = match arg(4).as_number().filter(|index| *index >= 1.0) {
                    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the compiler emits a positive one-based index")]
                    Some(index) => match loaded.body().code.constants.get(index as usize - 1) {
                        Some(Constant::Scope(scope)) => scope.variables.as_slice(),
                        _ => &[],
                    },
                    None => &[],
                };
                let module = match crate::compiler::compile_direct_unit(&j8framework::Source { text: &src, file: EVAL_FILE }, strict, s.lone_surrogates(), self.debug_info(), parameters, caller) {
                    Ok(m) => m,
                    Err(e) => return Err(a.raise(e)),
                };
                let main = self.load(a, module, Arc::from(&*src));
                let closure = Closure::new(main, arg(6).as_context());
                Ok(self.function_object(a, closure).into())
            }
            Runtime::DynamicImportCall => {
                let referrer = self.referrer(a, loaded);
                Ok(self.dynamic_import(a, &referrer, arg(1), arg(3))?.into())
            }
            Runtime::DefineAccessorPropertyUnchecked => {
                if let Some(o) = arg(0).as_object() {
                    if let Some(g) = arg(2).as_object() {
                        a.name_anonymous(g, arg(1), Some("get"))?;
                        a.define_accessor_keyed(o, arg(1), g, false, true)?;
                    }
                    if let Some(s) = arg(3).as_object() {
                        a.name_anonymous(s, arg(1), Some("set"))?;
                        a.define_accessor_keyed(o, arg(1), s, true, true)?;
                    }
                }
                Ok(Value::Undefined)
            }
            Runtime::InternalSetPrototype => {
                if let Some(o) = arg(0).as_object() {
                    match arg(1).kind() {
                        ValueKind::Object(p) => o.set_proto(a.mc, Some(p)),
                        ValueKind::Null => o.set_proto(a.mc, None),
                        _ => {}
                    }
                }
                Ok(arg(0))
            }
            other => Err(a.throw(ErrorKind::Syntax, &alloc::format!("runtime function {other:?} is not supported yet"))),
        }
    }

    /// An execution with no frame yet.
    fn state<'scope>(&self, a: &mut Scope<'scope, '_>) -> State<'scope> {
        let frames = self.spare_frames.borrow_mut().pop().unwrap_or_else(|| Vec::with_capacity(FRAMES_RESERVED));
        let mut regs = a.take_regs();
        regs.clear();
        let mut side = a.take_regs();
        side.clear();
        State { regs, side, frames, ..State::default() }
    }

    /// An execution of `closure`, called (or resumed) with `this` and `args`; its code is `ready`.
    #[expect(clippy::too_many_arguments, reason = "the parts of a call")]
    fn state_for<'scope>(
        &self,
        a: &mut Scope<'scope, '_>,
        loaded: &Loaded,
        closure: Closure<'scope>,
        callee: Value<'scope>,
        this: Value<'scope>,
        args: Args<'_, 'scope>,
        how: Opening<'scope>,
    ) -> State<'scope> {
        let mut st = self.state(a);
        let f = Self::open(a, &mut st, loaded, closure, callee, this, args, how, 0, NO_RESULT);
        st.frames.push(f);
        st
    }

    /// The intrinsic a `Runtime::Inline…` function runs.
    fn inline(rt: Runtime) -> Option<Intrinsic> {
        use Intrinsic as I;
        use Runtime as R;
        Some(match rt {
            R::InlineCopyDataProperties => I::CopyDataProperties,
            R::InlineCopyDataPropertiesWithExcludedPropertiesOnStack => I::CopyDataPropertiesWithExcludedPropertiesOnStack,
            R::InlineCreateJSGeneratorObject => I::CreateJSGeneratorObject,
            R::InlineAsyncFunctionEnter => I::AsyncFunctionEnter,
            R::InlineAsyncFunctionAwait => I::AsyncFunctionAwait,
            R::InlineAsyncFunctionResolve => I::AsyncFunctionResolve,
            R::InlineAsyncFunctionReject => I::AsyncFunctionReject,
            R::InlineCreateAsyncFromSyncIterator => I::CreateAsyncFromSyncIterator,
            R::InlineGeneratorGetResumeMode => I::GeneratorGetResumeMode,
            R::InlineAsyncGeneratorAwait => I::AsyncGeneratorAwait,
            R::InlineAsyncGeneratorYieldWithAwait => I::AsyncGeneratorYieldWithAwait,
            R::InlineAsyncGeneratorResolve => I::AsyncGeneratorResolve,
            R::InlineAsyncGeneratorReject => I::AsyncGeneratorReject,
            R::InlineGeneratorYieldResult => I::GeneratorYieldResult,
            R::InlineGeneratorClose => I::GeneratorClose,
            R::InlineGetImportMetaObject => I::GetImportMetaObject,
            _ => return None,
        })
    }

    /// Keeps the room `st` took for the next execution.
    fn recycle<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>) {
        a.give_regs(core::mem::take(&mut st.side));
        a.give_regs(core::mem::take(&mut st.regs));
        let mut frames = core::mem::take(&mut st.frames);
        frames.clear();
        let mut spare = self.spare_frames.borrow_mut();
        if spare.len() < SPARE_FRAMES {
            spare.push(frames);
        }
    }

    fn resume_open<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Resumed<'scope>, Error> {
        use j8framework::{CoroutineState as S, Settlement, Waiting as W};
        let level = self.deeper(a)?;
        a.check_stack()?;
        let (state, waiting, async_generator) = Self::coroutine_mut(a, co, |c| (c.state, core::mem::replace(&mut c.waiting, W::Nothing), c.requests.is_some()));
        let (mut mode, mut rethrow) = (mode, false);
        match waiting {
            W::Yield(_) if mode == Resume::Next => return Ok(Resumed::Step(Step::Yield(value))),
            W::Yield(_) => rethrow = true,
            W::Return => mode = if mode == Resume::Next { Resume::Return } else { Resume::Throw },
            W::Nothing | W::Await(_) | W::Rethrow => {
                if async_generator && mode == Resume::Return && state != S::Running {
                    Self::coroutine_mut(a, co, |c| c.waiting = W::Return);
                    return Ok(Resumed::Step(Step::Await(value)));
                }
            }
        }
        if state == S::Suspended {
            Self::coroutine_mut(a, co, |c| {
                c.state = S::Running;
                c.mode = mode;
                c.input = value;
                c.settlement = Settlement::Nothing;
                if rethrow {
                    c.waiting = W::Rethrow;
                }
            });
        }
        match (state, mode) {
            (S::Suspended, _) => {}
            (S::Running, _) => return Err(a.throw(ErrorKind::Type, "Generator is already running")),
            (S::Completed, Resume::Next) => return Ok(Resumed::Step(Step::Done(Value::Undefined))),
            (S::Completed, Resume::Return) => return Ok(Resumed::Step(Step::Done(value))),
            (S::Completed, Resume::Throw) => return Err(a.throw_value(value)),
        }
        let (callee, params) = Self::coroutine_mut(a, co, |c| (c.frame.closure, core::mem::take(&mut c.frame.params)));
        let Some(closure) = callee.as_object().and_then(|o| match &o.borrow().kind {
            ObjectKind::Function(c) => Some(*c),
            _ => None,
        }) else {
            unreachable!("a generator's function")
        };
        let (this, args) = params.split_first().map_or((Value::Undefined, &[][..]), |(t, rest)| (*t, rest));
        self.ready(a, self.function(closure.func))?;
        let st = self.state_for(a, self.function(closure.func), closure, callee, this, Args::Values(args), Opening::Resume(co));
        Self::coroutine_mut(a, co, |c| c.frame.params = params);
        Ok(Resumed::Frame(st, level))
    }

    fn resume_close<'scope>(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, r: Result<Value<'scope>, Error>) -> Result<Step<'scope>, Error> {
        use j8framework::{CoroutineState as S, Settlement, Waiting as W};
        let v = match r {
            Ok(v) => v,
            Err(e) => {
                Self::coroutine_mut(a, co, |c| c.state = S::Completed);
                return Err(e);
            }
        };
        let (suspended, waiting, settlement) = Self::coroutine_mut(a, co, |c| {
            let suspended = c.state == S::Suspended;
            if !suspended {
                c.state = S::Completed;
            }
            (suspended, c.waiting, core::mem::replace(&mut c.settlement, Settlement::Nothing))
        });
        match (suspended, waiting, settlement) {
            (true, W::Await(w) | W::Yield(w), _) => Ok(Step::Await(w)),
            (true, _, Settlement::Resolved(x)) => Ok(Step::Yield(x)),
            (true, ..) => Ok(Step::Yield(v)),
            (false, _, Settlement::Rejected(e)) => Err(a.throw_value(e)),
            (false, _, Settlement::Resolved(x)) => Ok(Step::Done(x)),
            (false, ..) => Ok(Step::Done(v)),
        }
    }

    fn frames<'s, 'scope: 's>(&'s self) -> impl Iterator<Item = (&'s State<'scope>, &'s Frame)> + 's {
        let mut at = self.active.0.get();
        let states = core::iter::from_fn(move || {
            let running = unsafe { at?.as_ref() };
            at = running.outer;
            Some(unsafe { running.state.cast::<State<'scope>>().as_ref() })
        });
        states.flat_map(|st| st.frames.iter().rev().map(move |f| (st, f)))
    }

    /// The functions that run, in the interpreter or as machine code, innermost first, until `see` has enough.
    fn each_running<'s>(&'s self, mut see: impl FnMut(RunsAt<'s>) -> ControlFlow<()>) -> ControlFlow<()> {
        let (mut active, mut machine) = (self.active.0.get(), self.machines.0.get());
        loop {
            // SAFETY: who runs them has them on its stack, and takes them out of the list before it returns
            let (running, mut entered) = (active.map(|r| unsafe { r.as_ref() }), false);
            let frames = running.map_or(&[][..], |r| unsafe { r.state.cast::<State<'_>>().as_ref() }.frames.as_slice());
            while let Some(m) = machine.map(|m| unsafe { m.as_ref() }).filter(|m| m.caller == active) {
                machine = m.outer;
                let mut outermost = None;
                if let Some(tier) = self.tier.as_deref() {
                    tier.running(m.context, &mut |w| {
                        let w = RunsAt { loaded: self.function(w.func), at: w.pc, construct: w.construct, frame: None };
                        outermost.replace(w).map_or(ControlFlow::Continue(()), &mut see)
                    })?;
                }
                if let Some(w) = outermost {
                    entered = m.entered;
                    see(RunsAt { construct: w.construct || entered && frames.last().is_some_and(|f| f.construct), ..w })?;
                }
            }
            let Some(running) = running else { return ControlFlow::Continue(()) };
            frames.iter().rev().skip(entered.into()).try_for_each(|f| see(RunsAt { loaded: unsafe { f.loaded.get() }, at: f.insn, construct: f.construct, frame: Some(NonNull::from(f)) }))?;
            active = running.outer;
        }
    }

    /// The function that runs `depth` calls around the innermost.
    fn runs(&self, depth: usize) -> Option<RunsAt<'_>> {
        let (mut left, mut found) = (depth, None);
        let _ = self.each_running(|r| {
            if left > 0 {
                left -= 1;
                return ControlFlow::Continue(());
            }
            found = Some(r);
            ControlFlow::Break(())
        });
        found
    }

    fn run_frame<'scope>(&self, a: &mut Scope<'scope, '_>, st: &mut State<'scope>, level: usize) -> Result<Value<'scope>, Error> {
        self.deep(level, || self.execute(a, st, &mut None).map(Outcome::returned))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mutability {
    Mutable,
    Const,
    FunctionName,
}

impl From<&ContextName> for Mutability {
    fn from(n: &ContextName) -> Self {
        match (n.function_name, n.constant) {
            (true, _) => Mutability::FunctionName,
            (false, true) => Mutability::Const,
            (false, false) => Mutability::Mutable,
        }
    }
}

enum Found<'scope> {
    Slot(JsEnv<'scope>, usize, Mutability),
    Import(j8framework::ResolvedBinding<'scope>),
    Object(JsObject<'scope>),
    With(JsObject<'scope>),
    Nothing,
}

/// Names an executor to `Invoke::find`.
struct ExecutorBrand;

impl Executor<'_> {
    /// [`Invoke::call`] of anything but a plain closure.
    fn call_other<'scope>(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>], level: usize, safe: bool) -> Result<Value<'scope>, Error> {
        // A native callee runs inside `resolve`. Its Rust caller keeps values across a plain call, so the native is a raw
        // frame unless the call is a safe one: a safe call the native makes (Array iteration, an embedder's
        // eval_code_safe) then waits, as it does beneath an execute entered with a plain call.
        let raw = (!safe).then(|| self.raw_frame(a.stop));
        let r = self.resolve(a, &[], callee, this, Args::Values(args), level);
        drop(raw);
        match r? {
            Callee::Done(v) => Ok(v),
            Callee::Closure { closure, callee, this, args } => {
                self.ready(a, self.code(&closure))?;
                let mut st = self.state_for(a, self.code(&closure), closure, callee, this, args.args(), Opening::Call);
                self.safe_next.set(safe);
                self.run_frame(a, &mut st, level)
            }
        }
    }
}

impl Executor<'_> {
    fn eval_file(src: &str) -> &str {
        Executor::source_url(src).unwrap_or(EVAL_FILE)
    }

    fn compile_eval(&self, a: &Scope<'_, '_>, src: &str, kind: j8framework::CodeKind, hidden: bool) -> Result<Program, Error> {
        CodeUnit::compile_eval(&j8framework::Source { text: src, file: Self::eval_file(src) }, kind, hidden, self.debug_info()).map(Program::from).map_err(|e| a.raise(e))
    }

    fn run_eval<'scope>(&self, a: &mut Scope<'scope, '_>, unit: Program, src: &str, safe: bool) -> Result<Value<'scope>, Error> {
        let main = self.load_script(a, unit, Self::eval_file(src), Arc::from(src));
        let level = self.deeper(a)?;
        self.deep(level, || self.run_script_from(a, main, safe))
    }
}

impl<'scope> Invoke<'scope> for Executor<'_> {
    fn spend(&self, a: &Scope<'scope, '_>, units: usize) {
        self.owe_nested(a, units);
    }

    fn find(&self, brand: TypeId) -> Option<NonNull<()>> {
        (brand == TypeId::of::<ExecutorBrand>()).then(|| NonNull::from(self).cast())
    }

    fn call(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let safe = a.gc_safe.replace(false);
        let level = self.deeper(a)?;
        a.check_stack()?;
        match callee.as_object().and_then(|o| o.closure()).filter(|c| !self.code(c).class_constructor) {
            Some(closure) => {
                let loaded = self.code(&closure);
                self.ready(a, loaded)?;
                let mut st = self.state_for(a, loaded, closure, callee, this, Args::Values(args), Opening::Call);
                self.safe_next.set(safe);
                self.run_frame(a, &mut st, level)
            }
            None => self.call_other(a, callee, this, args, level, safe),
        }
    }

    fn callback(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> j8framework::Callback<'scope> {
        // Machine code runs in the realm it is called in
        let here = |c: Closure<'scope>| self.code(&c).realm == a.realm() && self.ready(a, self.code(&c)).is_ok();
        let tier = self.tier().filter(|_| callee.as_object().and_then(|o| o.closure()).is_some_and(here));
        tier.and_then(|t| t.callback(self, a, callee, this)).unwrap_or_else(|| j8framework::Callback::from((callee, this)))
    }

    fn capture(&self, _: &Scope<'scope, '_>, limit: usize) -> Vec<j8framework::Captured> {
        let mut frames = Vec::new();
        let _ = self.each_running(|r| {
            if frames.len() == limit {
                return ControlFlow::Break(());
            }
            let reading = frames.is_empty() && self.reading.get();
            frames.push(j8framework::Captured { code: r.loaded.code(), at: u32::try_from(r.at).unwrap_or(u32::MAX), constructor: r.construct, reading });
            ControlFlow::Continue(())
        });
        frames
    }

    fn call_site(&self, a: &Scope<'scope, '_>, frame: &j8framework::Captured) -> j8framework::CallSite {
        let loaded: &Loaded = unsafe { frame.code.get() };
        let code = &loaded.body().code;
        let position = if frame.reading { code.read_position_at(frame.at) } else { code.position_at(frame.at) };
        let (line, column) = position.zip(loaded.script()).map_or((0, 0), |(p, s)| s.locate(p.place()));
        j8framework::CallSite { function: j8framework::HiddenSurrogates::shown(&loaded.func.name).into(), script: self.referrer(a, loaded).into(), line, column, constructor: frame.constructor }
    }

    fn taken_apart(&self, a: &Scope<'scope, '_>, value: Value<'scope>) -> Option<alloc::string::String> {
        self.not_taken_apart(a, value)
    }

    fn iterated(&self, a: &Scope<'scope, '_>, _: Value<'scope>) -> Option<alloc::string::String> {
        self.not_iterated(a)
    }

    fn collect(&self, a: &mut Scope<'scope, '_>, held: &mut [Value<'scope>]) -> bool {
        self.collect_in_native(a, held)
    }

    fn source_text(&self, a: &Scope<'scope, '_>, closure: &Closure<'scope>) -> Option<alloc::string::String> {
        let loaded = self.code(closure);
        if self.keeps_source(a, loaded) {
            return None;
        }
        let range = loaded.func.source.clone()?;
        loaded.script()?.text(range).map(Into::into)
    }

    fn closure_realm(&self, closure: &Closure<'scope>) -> u32 {
        self.code(closure).realm
    }

    fn frame_realm(&self, depth: usize) -> Option<u32> {
        self.runs(depth).map(|r| r.loaded.realm)
    }

    fn constructs(&self, closure: &Closure<'scope>) -> bool {
        let loaded: &Loaded = unsafe { closure.code.expect("closures carry their code").get() };
        loaded.constructs || loaded.class_constructor
    }

    fn is_sloppy_function(&self, closure: &Closure<'scope>) -> bool {
        let loaded: &Loaded = unsafe { closure.code.expect("closures carry their code").get() };
        loaded.constructs && loaded.wraps_this
    }

    fn require_module(&self, a: &mut Scope<'scope, '_>, path: &str, text: &str) -> Result<JsObject<'scope>, Error> {
        self.require_module(a, path, text)
    }

    fn eval_code(&self, a: &mut Scope<'scope, '_>, src: &str, kind: j8framework::CodeKind, hidden: bool) -> Result<Value<'scope>, Error> {
        let safe = a.gc_safe.replace(false);
        let unit = self.compile_eval(a, src, kind, hidden)?;
        self.run_eval(a, unit, src, safe)
    }

    fn eval_in(&self, a: &mut Scope<'scope, '_>, realm: ScopeLocal<'scope, j8framework::Context<'scope>>, src: &str, hidden: bool) -> Result<Result<Value<'scope>, Error>, Error> {
        let safe = a.gc_safe.replace(false);
        let unit = self.compile_eval(a, src, j8framework::CodeKind::Eval, hidden)?;
        Ok(a.enter_realm(realm, |a| self.run_eval(a, unit, src, safe)))
    }

    fn import(&self, a: &mut Scope<'scope, '_>, specifier: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let referrer = self.runs(0).map_or_default(|r| self.referrer(a, r.loaded));
        self.dynamic_import(a, &referrer, specifier, Value::Undefined)
    }

    fn resume(&self, a: &mut Scope<'scope, '_>, co: JsObject<'scope>, mode: Resume, value: Value<'scope>) -> Result<Step<'scope>, Error> {
        let safe = a.gc_safe.replace(false);
        match self.resume_open(a, co, mode, value)? {
            Resumed::Step(step) => Ok(step),
            Resumed::Frame(mut st, level) => {
                let mark = a.handles.len();
                a.handles.push(co.into());
                self.safe_next.set(safe);
                let r = self.run_frame(a, &mut st, level);
                let co = a.handles[mark].as_object().expect("a coroutine");
                a.handles.truncate(mark);
                self.resume_close(a, co, r)
            }
        }
    }

    fn construct(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let safe = a.gc_safe.replace(false);
        let level = self.deeper(a)?;
        a.check_stack()?;
        let mut st = self.state(a);
        // As in `call`: a native constructor runs inside `prepare`, beneath a Rust caller that keeps values.
        let raw = (!safe).then(|| self.raw_frame(a.stop));
        let by = if safe { Constructs::Safe } else { Constructs::Raw };
        let prepared = self.prepare(a, &mut st, callee, args.to_vec(), new_target, level, 0, NO_RESULT, by);
        drop(raw);
        match prepared {
            Ok(Prepared::Frame(f)) => {
                st.frames.push(f);
                self.safe_next.set(safe);
                self.run_frame(a, &mut st, level)
            }
            r => {
                self.recycle(a, &mut st);
                match r? {
                    Prepared::Done(v) => Ok(v),
                    Prepared::Frame(_) => unreachable!("handled above"),
                }
            }
        }
    }
}

#[derive(Collect)]
#[collect(no_drop)]
enum After<'scope> {
    /// The value is the job's.
    Value,
    Entry,
    /// A body of `Job::evaluation`.
    Module,
    Reaction(Option<j8framework::Capability<'scope>>),
    Await(JsObject<'scope>),
}

#[derive(Clone, Copy)]
enum Held {
    Value,
    Entry,
    Module,
    Reaction(bool),
    Await,
}

impl<'scope> After<'scope> {
    fn hold(self, a: &mut Scope<'scope, '_>) -> Held {
        match self {
            After::Value => Held::Value,
            After::Module => Held::Module,
            After::Entry => Held::Entry,
            After::Reaction(None) => Held::Reaction(false),
            After::Reaction(Some(c)) => {
                a.handles.extend([c.promise, c.resolve, c.reject]);
                Held::Reaction(true)
            }
            After::Await(co) => {
                a.handles.push(co.into());
                Held::Await
            }
        }
    }
}

impl Held {
    fn restore<'scope>(self, a: &mut Scope<'scope, '_>, mark: usize) -> After<'scope> {
        let held = a.handles.split_off(mark);
        match (self, held.as_slice()) {
            (Held::Reaction(true), &[promise, resolve, reject]) => After::Reaction(Some(j8framework::Capability { promise, resolve, reject })),
            (Held::Await, &[co]) => After::Await(co.as_object().expect("a held coroutine")),
            (Held::Reaction(false), &[]) => After::Reaction(None),
            (Held::Value, &[]) => After::Value,
            (Held::Module, &[]) => After::Module,
            (Held::Entry, &[]) => After::Entry,
            _ => unreachable!("the held values match what was held"),
        }
    }
}

#[derive(Collect)]
#[collect(no_drop)]
struct Execution<'scope> {
    state: State<'scope>,
    after: After<'scope>,
}

j8framework::paragc::brand!(
    ParkedBrand = for<'heap, 'scope> j8framework::GcCell<'scope, Option<Execution<'scope>>>
);

type Parked<'p> = j8framework::ScopeGlobal<'p, ParkedBrand>;

type Root<'p> = j8framework::ScopeGlobal<'p, j8framework::ValueBrand>;

enum Work<'p> {
    Script {
        module: Box<Program>,
        file: alloc::string::String,
        text: Arc<str>,
    },
    Module {
        text: alloc::string::String,
        file: alloc::string::String,
    },
    Entry {
        text: alloc::string::String,
        file: alloc::string::String,
    },
    /// Calls the default export of an entry module once it is evaluated.
    Default {
        module: u32,
        file: alloc::string::String,
    },
    Call {
        callee: Root<'p>,
        args: Vec<Root<'p>>,
    },
    Settle {
        settle: j8framework::Settle,
        resolve: Root<'p>,
        reject: Option<Root<'p>>,
        realm: u32,
    },
    Drain,
    Spent,
}

enum Next<'scope> {
    Run(Execution<'scope>),
    Paused,
    Done,
}

/// One entry into JavaScript: a script, a module, a call or the settling of a promise. However it starts, it runs the same way: in slices, until its
/// code and every microtask have run.
pub struct Job<'p> {
    work: Work<'p>,
    parked: Option<Parked<'p>>,
    evaluation: Option<j8framework::Evaluating>,
    value: Option<Root<'p>>,
    entry: Option<Root<'p>>,
    /// What the code threw: the job fails with it once its microtasks have run.
    thrown: Option<Root<'p>>,
    /// Its microtask checkpoint has begun.
    draining: bool,
}

impl<'p> From<Work<'p>> for Job<'p> {
    fn from(work: Work<'p>) -> Self {
        Self { work, parked: None, evaluation: None, value: None, entry: None, thrown: None, draining: false }
    }
}

impl<'p> Job<'p> {
    pub(crate) fn call(callee: Root<'p>, args: Vec<Root<'p>>) -> Self {
        Self::from(Work::Call { callee, args })
    }

    pub(crate) fn settle(settle: j8framework::Settle, resolve: Root<'p>, reject: Option<Root<'p>>, realm: u32) -> Self {
        Self::from(Work::Settle { settle, resolve, reject, realm })
    }
}

impl<'p> Executor<'p> {
    pub const SLICE: usize = 100_000;

    pub fn start(&self, src: &j8framework::Source<'_>, kind: j8framework::ScriptKind) -> Result<Job<'p>, Error> {
        Ok(Job::from(match kind {
            j8framework::ScriptKind::Classic => Work::Script { module: Box::new(Program::script(src, self.debug_info())?), file: src.file.into(), text: src.text.into() },
            j8framework::ScriptKind::Shared => Work::Script {
                module: match &self.cache {
                    Some(cache) => Box::new(cache.script(src, self.debug_info())?),
                    None => Box::new(Program::script(src, self.debug_info())?),
                },
                file: src.file.into(),
                text: src.text.into(),
            },
            j8framework::ScriptKind::Module => Work::Module { text: src.text.into(), file: src.file.into() },
            j8framework::ScriptKind::Entry => Work::Entry { text: src.text.into(), file: src.file.into() },
        }))
    }

    pub fn checkpoint() -> Job<'p> {
        Job::from(Work::Drain)
    }

    pub fn resume(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        job: &mut Job<'p>,
        quota: &mut j8framework::Quota,
    ) -> Result<Option<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>>, Error> {
        let mut budget = Some(quota.left());
        let done = isolate.enter(cx, self, |a| self.advance(a, job, &mut budget));
        let (used, owed) = (quota.left() - budget.unwrap_or(0), self.owed.take());
        if let Some(m) = &self.meter {
            m.pay(used.saturating_add(owed));
        }
        quota.spend(used);
        quota.charge(owed);
        if done? {
            return Ok(job.value.take());
        }
        quota.spend(quota.left());
        Ok(None)
    }

    fn advance<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<bool, Error> {
        loop {
            match self.step(a, job, budget) {
                Ok(None) => {}
                Ok(Some(done)) => return Ok(done),
                // Its microtasks run all the same
                Err(Error::Exception) if !matches!(job.work, Work::Spent) => {
                    let thrown = a.take_exception();
                    if job.thrown.is_none() {
                        job.thrown = Some(a.global(thrown));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Runs one piece of `job`: Some(false) when the budget is spent, Some(true) when the job is over.
    fn step<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<Option<bool>, Error> {
        let running = match job.parked.take() {
            Some(root) => j8framework::CellExt::borrow_mut(a.mc.fetch(&root), a.mc).take().expect("a parked execution"),
            None => match self.next_running(a, job, budget)? {
                Next::Run(r) => r,
                Next::Paused => return Ok(Some(false)),
                Next::Done => return Self::conclude(a, job).map(|()| Some(true)),
            },
        };
        let Execution { mut state, after } = running;
        let mark = a.handles.len();
        let held = after.hold(a);
        let r = self.execute(a, &mut state, budget);
        let after = held.restore(a, mark);
        let r = match r {
            Ok(Outcome::Paused(state)) => {
                job.parked = Some(a.mc.stash::<ParkedBrand>(a.mc.alloc(j8framework::GcCell::new(a.mc, Some(Execution { state: *state, after })))));
                return Ok(Some(false));
            }
            Ok(Outcome::Return(v)) => Ok(v),
            Err(e) => Err(e),
        };
        self.finished(a, job, after, r).map(|()| None)
    }

    /// The result of `job`, whose code and microtasks have all run.
    fn conclude(a: &mut Scope<'_, '_>, job: &mut Job<'p>) -> Result<(), Error> {
        if let Some(thrown) = job.thrown.take() {
            let thrown = a.local(&thrown);
            return Err(a.rethrow(thrown));
        }
        if let Some(entry) = job.entry.take() {
            let promise = a.local(&entry);
            match Scope::promise_state(promise) {
                Some(j8framework::Settled::Rejected(reason)) => return Err(a.throw_value(reason)),
                Some(j8framework::Settled::Pending) => {
                    if let Some(p) = promise.as_object() {
                        a.set_promise_handled(p, false);
                    }
                }
                _ => {}
            }
            job.value = Some(entry);
        }
        if job.value.is_none() {
            job.value = Some(a.global(Value::Undefined));
        }
        Ok(())
    }

    /// Calls `callee` as a piece of `job`: as an execution of its own when it is a function of the program's, at once when it is a native.
    fn calling<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, callee: Value<'scope>, args: &[Value<'scope>], after: After<'scope>) -> Result<Option<Next<'scope>>, Error> {
        if let Some(state) = self.opened(a, callee, args) {
            return Ok(Some(Next::Run(Execution { state, after })));
        }
        let r = a.holding(&mut [], |a| a.call(callee, Value::Undefined, args)).0;
        self.finished(a, job, after, r).map(|()| None)
    }

    fn opened<'scope>(&self, a: &mut Scope<'scope, '_>, callee: Value<'scope>, args: &[Value<'scope>]) -> Option<State<'scope>> {
        let closure = callee.as_object()?.closure()?;
        let loaded = self.code(&closure);
        // One that does not compile throws where it is called as any other callee
        let ready = !loaded.class_constructor && self.ready(a, loaded).is_ok();
        ready.then(|| self.state_for(a, loaded, closure, callee, Value::Undefined, Args::Values(args), Opening::Call))
    }

    fn next_running<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, budget: &mut Option<usize>) -> Result<Next<'scope>, Error> {
        loop {
            if let Some(evaluation) = &mut job.evaluation {
                let Some(body) = a.next_module(evaluation)? else {
                    job.evaluation = None;
                    continue;
                };
                if let Some(next) = self.calling(a, job, body.into(), &[], After::Module)? {
                    return Ok(next);
                }
                continue;
            }
            match &mut job.work {
                Work::Script { .. } => {
                    let Work::Script { module, file, text } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a script") };
                    let main = self.load_script(a, *module, &file, text);
                    return Ok(Next::Run(Execution { state: self.script_state(a, main)?, after: After::Value }));
                }
                Work::Module { .. } => {
                    let Work::Module { text, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a module") };
                    let module = self.load_module(a, &file, &text)?;
                    Self::link(a, module, &mut Vec::new())?;
                    job.evaluation = Some(a.start_evaluation(module));
                    let promise = a.evaluation_promise(module);
                    a.set_promise_handled(promise, true);
                    job.entry = Some(a.global(promise.into()));
                }
                Work::Entry { .. } => {
                    let Work::Entry { text, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("an entry module") };
                    let module = self.load_entry(a, &file, &text)?;
                    Self::link(a, module, &mut Vec::new())?;
                    a.check_evaluates_at_once(module)?;
                    job.evaluation = Some(a.start_evaluation(module));
                    job.work = Work::Default { module, file };
                }
                Work::Default { .. } => {
                    let Work::Default { module, file } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("an evaluated entry module") };
                    let namespace = a.evaluated_namespace(module)?;
                    let entry = a.get_named(namespace.into(), "default")?;
                    if !a.is_callable(entry) {
                        return Err(a.throw(ErrorKind::Type, &alloc::format!("{file}: an entry module's default export is a function that takes the host object")));
                    }
                    let host = a.host_object();
                    if let Some(next) = self.calling(a, job, entry, &[host.into()], After::Entry)? {
                        return Ok(next);
                    }
                }
                Work::Call { .. } => {
                    let Work::Call { callee, args } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a call") };
                    let callee = a.local(&callee);
                    let args: Vec<Value<'scope>> = args.iter().map(|v| a.local(v)).collect();
                    if let Some(next) = self.calling(a, job, callee, &args, After::Value)? {
                        return Ok(next);
                    }
                }
                Work::Settle { .. } => {
                    let Work::Settle { settle, resolve, reject, realm } = core::mem::replace(&mut job.work, Work::Drain) else { unreachable!("a promise to settle") };
                    a.in_realm(realm, |a| Self::settle(a, settle, &resolve, reject.as_ref()))?;
                }
                Work::Drain => {
                    if *budget == Some(0) {
                        return Ok(Next::Paused);
                    }
                    *budget = budget.map(|b| b - 1);
                    if !core::mem::replace(&mut job.draining, true) {
                        a.begin_checkpoint();
                    }
                    let Some(next) = a.next_job() else {
                        job.work = Work::Spent;
                        return Ok(Next::Done);
                    };
                    if let Some(r) = self.job_running(a, job, next)? {
                        return Ok(Next::Run(r));
                    }
                }
                Work::Spent => return Ok(Next::Done),
            }
        }
    }

    fn settle(a: &mut Scope<'_, '_>, settle: j8framework::Settle, resolve: &Root<'p>, reject: Option<&Root<'p>>) -> Result<(), Error> {
        let (target, value) = match settle(a) {
            Ok(v) => (resolve, v),
            Err(Error::Exception) => (reject.ok_or(Error::Exception)?, a.take_exception()),
            Err(Error::Parked(ticket)) => {
                let _ = a.unpark(ticket);
                (reject.ok_or(Error::Exception)?, a.take_exception())
            }
            Err(e) => {
                let message = alloc::string::ToString::to_string(&e);
                let _ = a.throw(ErrorKind::Error, &message);
                (reject.ok_or(Error::Exception)?, a.take_exception())
            }
        };
        let f = a.local(target);
        a.call(f, Value::Undefined, &[value]).map(drop)
    }

    fn job_running<'scope>(&self, a: &mut Scope<'scope, '_>, all: &mut Job<'p>, job: j8framework::Job<'scope>) -> Result<Option<Execution<'scope>>, Error> {
        use j8framework::{Job as J, Reaction as R};
        match job {
            J::Reaction { reaction: R::Then { on_fulfilled, on_rejected, capability }, value, rejected } => {
                let handler = if rejected { on_rejected } else { on_fulfilled };
                if let Some(state) = self.opened(a, handler, &[value]) {
                    return Ok(Some(Execution { state, after: After::Reaction(capability) }));
                }
            }
            J::Reaction { reaction: R::Module { module, realm }, value, rejected } => {
                all.evaluation = Some(a.module_settled(module, realm, value, rejected)?);
                return Ok(None);
            }
            J::Import { module, promise, realm } => {
                all.evaluation = Some(a.start_import(module, realm, promise));
                return Ok(None);
            }
            J::Reaction { reaction: R::Await { coroutine }, value, rejected } if !Self::coroutine(coroutine, |c| c.requests.is_some()) => {
                let promise = Self::coroutine(coroutine, |c| c.promise);
                let mode = if rejected { Resume::Throw } else { Resume::Next };
                return match self.resume_open(a, coroutine, mode, value) {
                    Ok(Resumed::Frame(state, _)) => Ok(Some(Execution { state, after: After::Await(coroutine) })),
                    Ok(Resumed::Step(step)) => a.driven(promise, Ok(step)).map(|()| None),
                    Err(e) => a.driven(promise, Err(e)).map(|()| None),
                };
            }
            _ => {}
        }
        a.run_job_safe(job)?;
        Ok(None)
    }

    fn finished<'scope>(&self, a: &mut Scope<'scope, '_>, job: &mut Job<'p>, after: After<'scope>, r: Result<Value<'scope>, Error>) -> Result<(), Error> {
        match after {
            After::Value => job.value = Some(a.global(r?)),
            After::Module => {
                let Some(evaluation) = &mut job.evaluation else { unreachable!("a module's body ran") };
                a.module_ran(evaluation, r)?;
            }
            After::Entry => job.entry = Some(a.global(r?)),
            After::Reaction(capability) => a.reacted(capability, r)?,
            After::Await(co) => {
                let promise = Self::coroutine(co, |c| c.promise);
                let step = self.resume_close(a, co, r);
                a.driven(promise, step)?;
            }
        }
        Ok(())
    }

    pub fn eval(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        self.run_to_end(isolate, cx, src, j8framework::ScriptKind::Classic)
    }

    pub fn eval_module(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        self.run_to_end(isolate, cx, src, j8framework::ScriptKind::Module)
    }

    pub fn run_to_end(
        &self,
        isolate: &mut j8framework::Isolate<'p>,
        cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
        src: &j8framework::Source<'_>,
        kind: j8framework::ScriptKind,
    ) -> Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error> {
        let mut job = self.start(src, kind)?;
        loop {
            if let Some(g) = self.resume(isolate, cx, &mut job, &mut j8framework::Quota::from(Self::SLICE))? {
                return Ok(g);
            }
        }
    }
}
