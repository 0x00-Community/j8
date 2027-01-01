//! The optimizing tier for JavaScript functions: when they are compiled, and what is known of the code. Graphs are built from the instructions
//! (`js_source`), and jellygas makes machine code of them; where that leaves, the frames go back to the interpreter (`runtime`).

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell, RefMut};
use core::ops::ControlFlow;
use core::ptr::NonNull;

use j8bytecode::Op as Bytecode;
use j8executor::{Compiled, DeoptFrame, Entry, Tier, Tiered, WaitsAt, WasmJitFunction};
use j8framework::{Callback, ExternalCharge, FuncId, Mutation, Scope, ShapeKey, Value};
use jellygas::{Backend, Context, FrameState, Graph, Op, Rep, V};

use crate::background::{Answer, Background, Compilers, HOST, Machine, Worker, guarded};
use crate::callback::NativeCallback;
use crate::entries::{Entries, Installed, Target};
use crate::js_nodes::{Expanded, Expansion, Global, Helper, HelperCall, Host, Js, JsNode, Keeping, Place};
use crate::js_source::{HINT_FLOAT, HINT_GENERIC, HINT_NO_INLINE, HINT_SEEN, HINT_SHAPES, Hints, NATIVE_ARGS, Realm, Unit};
use crate::runtime::{self, Ctx};
use crate::shared::{Kind, Reason, Record, Shared};
use crate::sysv::sysv;
use crate::wasm;

/// What is left of a graph when its code is installed: the frames of its exits.
struct Meta {
    states: Vec<FrameState<Js>>,
    root: FuncId,
    kind: Kind,
    places: Vec<Place>,
    /// Whether it has a [`Record`](crate::shared::Record).
    linked: bool,
    /// The instructions that it leaves at because the interpreter had not run them.
    unrun: BTreeSet<(FuncId, u32)>,
}

/// Machine code has left.
pub struct Exit {
    meta: Rc<Meta>,
    state: u32,
    pub reason: Reason,
    /// What it ran and has not charged.
    pub owed: u32,
    inst: V,
    /// The function and the instruction what failed was at, when it was moved from there.
    was: Option<(FuncId, u32)>,
    /// What the state reads: values, their bits and types.
    words: Vec<(V, u64, Rep)>,
}

impl Exit {
    pub fn state(&self) -> &FrameState<Js> {
        &self.meta.states[self.state as usize]
    }

    /// The bits and the type of a value the state reads.
    pub fn value(&self, v: V) -> (u64, Rep) {
        let i = self.words.binary_search_by_key(&v, |w| w.0).expect("an exit has what its state reads");
        (self.words[i].1, self.words[i].2)
    }

    pub fn is_native(&self) -> bool {
        matches!(self.meta.kind, Kind::Native(_))
    }

    /// Whether the code has a [`Record`](crate::shared::Record).
    pub fn is_linked(&self) -> bool {
        self.meta.linked
    }
}

#[derive(Default)]
struct Func {
    enter: Option<usize>,
    loops: BTreeMap<usize, Loop>,
    /// Where the address is of what a call of it enters: its native code, or the interpreter while there is none.
    cell: Option<Box<Cell<u64>>>,
    native_calls: u32,
    /// How often the code its calls enter guessed wrong.
    deopts: u32,
    /// How often its code reached what the interpreter had not run, since it was last given up for that.
    unseen: u32,
    /// How often it was given up for that.
    rounds: u32,
    native_never: bool,
    /// Whether it is quiet ([`Keeping`]), once its native code was built.
    quiet: Option<bool>,
    /// Its code left at once for something that is not compiled: it is entered in its loops only.
    enter_never: bool,
}

/// The code of a loop. What is wrong with it is so for no other loop of the function, nor for its calls.
#[derive(Default)]
struct Loop {
    code: Option<usize>,
    /// What going in and out cost more than the code saved, in steps.
    debt: u64,
    deopts: u32,
    never: bool,
}

impl Func {
    /// How often code may reach what the interpreter had not run until it is made anew with what was learned.
    const UNSEEN: u32 = 8;

    /// Takes note that its code reached such a thing. Whether the code is to be given up: each time it takes twice as often, as making it costs
    /// more than leaving it now and then.
    fn reached(&mut self) -> bool {
        self.unseen += 1;
        let over = self.unseen >= Self::UNSEEN << self.rounds.min(16);
        if over {
            self.unseen = 0;
            self.rounds += 1;
        }
        over
    }
}

impl Loop {
    /// The steps an entry has to run to be worth it. Going in and out takes about 0.9 µs, and so does the interpreter for 40 to 140 steps, depending
    /// on what they do. This is towards the lower end: a loop kept in vain loses a part of that time, one given up in vain much more.
    const ENTRY: u64 = 64;

    /// The debt at which the loop is left to the interpreter for a while.
    const LIMIT: u64 = Self::ENTRY * MAX_DEOPTS as u64;

    /// Takes note of an entry that ran `steps`.
    fn ran(&mut self, steps: u64) {
        self.debt = (self.debt + Self::ENTRY).saturating_sub(steps);
        if self.debt >= Self::LIMIT {
            self.debt = 2 * Self::LIMIT;
        }
    }

    /// Whether the interpreter, which asks for the code, goes on alone. In debt it does so until it has asked a number of times: the loop may go
    /// round more often by then.
    fn declines(&mut self) -> bool {
        let owes = self.debt >= Self::LIMIT;
        if owes {
            self.debt -= Self::ENTRY;
        }
        owes || self.never || self.deopts >= MAX_DEOPTS
    }
}

/// Where machine code loads a global.
struct Site {
    global: Global,
    #[expect(dead_code, reason = "owned for its address only")]
    cache: Box<[u64; 2]>,
}

/// What machine code refers to by number.
#[derive(Default)]
struct Code {
    meta: Option<Rc<Meta>>,
    calls: Vec<HelperCall>,
}

/// Code whose graph is built.
struct Draft {
    code: u32,
    start: std::time::Instant,
    built: core::time::Duration,
    unrun: BTreeSet<(FuncId, u32)>,
}

struct Pending {
    draft: Draft,
    answer: Answer<Result<Made, String>>,
}

/// A graph to compile.
struct Job {
    graph: Graph<Js>,
    name: String,
    kind: Kind,
    /// The number of the code: its exits and helper calls are numbered in it.
    code: u32,
    keeping: Keeping,
}

/// A compiled graph.
struct Made {
    code: jellygas::Compiled,
    states: Vec<FrameState<Js>>,
    expanded: Expanded,
}

impl Job {
    fn compile(mut self, backend: &Backend) -> Result<Made, String> {
        let host = Host {
            helper: runtime::j8_helper as *const () as usize as u64,
            alloc: runtime::j8_alloc as *const () as usize as u64,
            store: runtime::j8_store as *const () as usize as u64,
            enter: runtime::j8_enter as *const () as usize as u64,
        };
        let first = u64::from(self.code) << u32::BITS;
        self.graph.optimize();
        let expanded = Expansion::new(host, first, self.keeping).run(&mut self.graph);
        // The context, and the callee, its receiver and the arguments or the window and the header of a frame
        let params = if matches!(self.kind, Kind::Native(_)) { 3 + NATIVE_ARGS } else { 3 };
        let host = jellygas::Host { resume: runtime::j8_deopt as *const () as usize, poll: runtime::j8_poll as *const () as usize, first, values: Context::<Shared>::AT };
        let code = backend.compile(&self.graph, &self.name, params, &host)?;
        Ok(Made { code, states: self.graph.into_states(), expanded })
    }
}

/// Something given to the compiler.
pub enum Work<T> {
    /// `None` when it cannot be done.
    Done(Option<T>),
    Later(Answer<T>),
}

#[derive(Default)]
struct State {
    sites: Vec<Site>,
    /// Of the functions that got hot.
    funcs: BTreeMap<u32, Func>,
    /// The native code of each function.
    entries: Entries,
    codes: Vec<Code>,
    /// The code that is being compiled in the background.
    pending: BTreeMap<(u32, Kind), Pending>,
    /// The WebAssembly functions that are, by address.
    pending_wasm: BTreeMap<wasm::Asked, wasm::Pending>,
    installed: Installed,
    hints: Hints,
    /// What `State::bytes` said last, in the heap's use.
    charge: Option<ExternalCharge>,
}

impl State {
    /// The part of the heap's limit that is for machine code, and the most there is for it.
    const SHARE: usize = 8;
    const MOST: usize = 64 << 20;

    /// What grows with the functions that are compiled, and stays when they are dropped.
    fn bytes(&self) -> usize {
        self.installed.bytes() + self.entries.bytes() + self.funcs.len() * size_of::<(u32, Func)>()
    }

    /// Whether what is not compiled yet stays interpreted: a script that makes functions without end goes on, slower.
    fn is_full(&self, a: &Scope<'_, '_>) -> bool {
        self.bytes() >= a.heap_limit().map_or(Self::MOST, |limit| (limit / Self::SHARE).min(Self::MOST))
    }

    /// Has the heap count what was added, so that its limit holds for it too.
    fn count(&mut self, mc: &Mutation<'_>) {
        let bytes = self.bytes();
        match &mut self.charge {
            Some(c) => c.grow(bytes.saturating_sub(c.bytes())),
            none => *none = Some(mc.gc_scope().charge_held(bytes)),
        }
    }
}

pub struct Jit {
    threshold: u32,
    debug: Debug,
    ctx: Cell<Option<Box<Ctx>>>,
    ctxs: RefCell<Vec<Box<Ctx>>>,
    epoch: Cell<u64>,
    /// How often native code was installed or given up.
    installs: Cell<u64>,
    /// No machine code is to be entered ([`Tier::stand_by`]).
    standing_by: Cell<bool>,
    st: RefCell<State>,
    /// Compiles on this thread, while the script waits.
    here: RefCell<Worker>,
    /// Compiles on others, unless the script is to wait; `None` when they don't start.
    background: Option<core::cell::OnceCell<Option<Background>>>,
    /// Told of every graph before it is built.
    #[cfg(test)]
    building: Option<Building>,
    /// Sees each graph before it is compiled.
    #[cfg(test)]
    pub(crate) drawn: Option<Drawn>,
}

#[cfg(test)]
type Building = Box<dyn Fn(FuncId, Kind)>;

#[cfg(test)]
pub(crate) type Drawn = Box<dyn Fn(&mut Graph<Js>)>;

impl Default for Jit {
    /// Compiles in the background.
    fn default() -> Self {
        Self::from(Jit::THRESHOLD).in_background()
    }
}

/// Compiles what was called or went round this often, while the script waits: what is compiled when does not depend on the
/// machine.
impl From<u32> for Jit {
    fn from(threshold: u32) -> Self {
        Self {
            threshold,
            debug: Debug::from_env(),
            ctx: Cell::new(None),
            ctxs: RefCell::new(Vec::new()),
            epoch: Cell::new(1),
            installs: Cell::new(0),
            standing_by: Cell::new(false),
            st: RefCell::new(State::default()),
            here: RefCell::default(),
            background: None,
            #[cfg(test)]
            building: None,
            #[cfg(test)]
            drawn: None,
        }
    }
}

struct Debug {
    log: bool,
    ir: bool,
    bin: Option<std::ffi::OsString>,
}

impl Debug {
    fn from_env() -> Self {
        Debug { log: std::env::var_os("J8_JIT_LOG").is_some(), ir: std::env::var_os("J8_JIT_IR").is_some(), bin: std::env::var_os("J8_JIT_BIN") }
    }
}

const MAX_DEOPTS: u32 = 24;

/// Compiled code entered from an interpreter frame: the context, the frame's window `r0…` and its header.
type EntryFn = sysv!(unsafe fn(*mut Ctx, *mut Value<'static>, *mut Value<'static>) -> u64);

impl Jit {
    /// Compiling takes milliseconds, on another thread, and the script waits about 0.1 ms for the graph: what runs on gains by an early start, and many
    /// functions that stop soon after it lose. With 1000 what runs on gains no more, and more is compiled for nothing.
    pub const THRESHOLD: u32 = 2000;

    pub fn threshold(&self) -> u32 {
        self.threshold
    }

    /// Compiles on threads of its own; functions stay interpreted until their code is ready.
    #[must_use]
    pub fn in_background(mut self) -> Self {
        self.background = Some(core::cell::OnceCell::new());
        self
    }

    /// Compiles with what others know of the `machine`, or come to know.
    #[must_use]
    pub fn with_machine(mut self, machine: &Machine) -> Self {
        self.here = RefCell::new(machine.clone().into());
        self
    }

    /// Code `number >> 32` and the place in it.
    fn numbered(number: u64) -> (usize, usize) {
        let part = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        (part(number >> u32::BITS), part(number & u64::from(u32::MAX)))
    }

    pub(crate) fn call(&self, id: u64) -> HelperCall {
        let (code, i) = Self::numbered(id);
        self.st.borrow().codes[code].calls[i]
    }

    pub(crate) fn spare_ctx(&self) -> Option<Box<Ctx>> {
        self.ctx.take().or_else(|| self.ctxs.borrow_mut().pop())
    }

    pub(crate) fn recycle(&self, ctx: Box<Ctx>) {
        if let Some(prev) = self.ctx.replace(Some(ctx)) {
            let mut v = self.ctxs.borrow_mut();
            if v.len() < 8 {
                v.push(prev);
            }
        }
    }

    /// Machine code entered below this goes back to the interpreter: what it calls still has to find room above the limit of the scope.
    pub(crate) fn stack_floor(a: &Scope<'_, '_>) -> u64 {
        let floor = (a.stack_limit() as u64).saturating_add(runtime::STACK_MARGIN);
        #[cfg(windows)]
        let floor = floor.max(runtime::stack_low().saturating_add(runtime::STACK_ROOM));
        floor
    }

    /// Whether it is worth entering machine code here.
    pub(crate) fn stack_room(a: &Scope<'_, '_>) -> bool {
        let here = 0u8;
        let at = core::ptr::from_ref(&here) as u64;
        at > Self::stack_floor(a).saturating_add(runtime::STACK_ROOM)
    }

    /// Machine code moved its epoch on to `e` (`Op::GlobalStored`): those given out later are past it, so that no two
    /// states of the globals share one.
    pub(crate) fn reach(&self, e: u64) {
        self.epoch.set(self.epoch.get().max(e));
    }

    pub(crate) fn bump(&self) -> u64 {
        let e = self.epoch.get() + 1;
        self.epoch.set(e);
        e
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.get()
    }

    pub(crate) fn installs(&self) -> u64 {
        self.installs.get()
    }

    pub(crate) fn native_code(&self, f: FuncId) -> Option<Target> {
        if self.standing_by.get() { None } else { self.st.borrow().entries.get(f) }
    }

    pub(crate) fn may_be_native(&self, f: FuncId) -> bool {
        self.st.borrow().funcs.get(&f.0).is_none_or(|f| !f.native_never)
    }

    pub(crate) fn site(&self, k: u32) -> Global {
        self.st.borrow().sites[k as usize].global
    }

    /// The exit the machine code that runs in `ctx` has left by.
    pub(crate) fn left(&self, ctx: &Ctx) -> Exit {
        let st = self.st.borrow();
        let (code, _) = Self::numbered(ctx.engine.exit);
        let meta = st.codes[code].meta.clone().expect("the code that runs is installed");
        let left = st.installed.left(&ctx.engine).expect("machine code leaves by an exit it has");
        let exit = left.exit;
        let mut read = Vec::new();
        meta.states[exit.state as usize].values(|v| read.push(v));
        read.sort_unstable();
        read.dedup();
        let words = read.into_iter().filter_map(|v| left.word(&ctx.engine, v).map(|(bits, rep)| (v, bits, rep))).collect();
        let was = exit.was.and_then(|s| meta.states[s as usize].frames.last()).map(|f| (f.func.id, f.pc));
        Exit { state: exit.state, reason: Reason::noted(exit.why), owed: exit.owed, inst: exit.inst, was, words, meta }
    }

    /// The frames that the machine code of `place` wrote down, as if it had left; `word` gives the words.
    pub(crate) fn written(&self, place: u64, word: impl Fn(usize) -> u64) -> Exit {
        let (meta, i) = self.code_of(place);
        let place = &meta.places[i];
        let mut read = Vec::new();
        meta.states[place.state as usize].values(|v| read.push(v));
        let mut words: Vec<(V, u64, Rep)> = read.into_iter().zip(place.words(word)).map(|(v, (bits, rep))| (v, bits, rep)).collect();
        words.sort_unstable_by_key(|w| w.0);
        words.dedup_by_key(|w| w.0);
        let state = place.state;
        Exit { meta, state, reason: Reason::Collected, owed: 0, inst: 0, was: None, words }
    }

    /// The code a place is in, by its number in a [`Record`], and its number there.
    fn code_of(&self, place: u64) -> (Rc<Meta>, usize) {
        let (code, i) = Self::numbered(place & !Record::KNOWN);
        (self.st.borrow().codes[code].meta.clone().expect("the code that runs is installed"), i)
    }

    /// The functions that wait at a place, innermost first, and where.
    pub(crate) fn waiting(&self, place: u64, mut see: impl FnMut(WaitsAt) -> ControlFlow<()>) -> ControlFlow<()> {
        let (meta, i) = self.code_of(place);
        let frames = &meta.states[meta.places[i].state as usize].frames;
        // A frame whose callee was inlined goes on behind the call; whether the function the interpreter entered constructs, that knows
        frames.iter().rev().enumerate().try_for_each(|(i, f)| see(WaitsAt { func: f.func.id, pc: f.pc as usize - usize::from(i > 0), construct: f.func.construct && f.func.argc.is_some() }))
    }

    fn func(st: &mut State, f: FuncId) -> &mut Func {
        st.funcs.entry(f.0).or_default()
    }

    /// Takes note that machine code left by `d` for `reason`.
    pub(crate) fn learn(&self, exe: &j8executor::Executor, d: &Exit, reason: Reason) {
        let Meta { root, kind, .. } = *d.meta;
        let frames = &d.state().frames;
        let Some(at) = frames.last() else { return };
        let osr = matches!(kind, Kind::Osr(_));
        let reason = match reason {
            Reason::Always if d.meta.unrun.contains(&(at.func.id, at.pc)) => Reason::Unseen,
            Reason::Always if osr => Reason::Left,
            _ => reason,
        };
        if self.debug.log {
            std::eprintln!("j8jit: deopt {root:?} {kind:?} at {:?}@{} ({reason:?}, v{})", at.func.id, at.pc, d.inst);
        }
        let mut key = d.was.map_or((at.func.id.0, at.pc), |(f, pc)| (f.0, pc));
        let mut st = self.st.borrow_mut();
        let unseen = reason == Reason::Unseen;
        let bits = match reason {
            Reason::Unseen => HINT_SEEN,
            Reason::Int => HINT_FLOAT,
            // Where a property was loaded, the cache can tell of more shapes than one
            Reason::Shape if matches!(exe.jit_function(FuncId(key.0)).insn(key.1 as usize).op(), Some(Bytecode::GetNamed | Bytecode::CallNamed)) => match st.hints.get(&key) {
                Some(had) if had & HINT_SHAPES != 0 => HINT_GENERIC,
                _ => HINT_SHAPES,
            },
            Reason::Number | Reason::Shape => HINT_GENERIC,
            Reason::Func => HINT_NO_INLINE | HINT_GENERIC,
            Reason::Poll | Reason::Throw | Reason::Handed | Reason::Collected | Reason::Hole | Reason::Depth | Reason::Left => return,
            Reason::Always => match frames.len().checked_sub(2).map(|i| &frames[i]) {
                Some(caller) => {
                    key = (caller.func.id.0, caller.pc.saturating_sub(1));
                    HINT_NO_INLINE
                }
                None => {
                    let f = Self::func(&mut st, root);
                    f.enter_never = true;
                    f.native_never = true;
                    0
                }
            },
        };
        *st.hints.entry(key).or_default() |= bits;
        let f = Self::func(&mut st, root);
        if unseen && !f.reached() {
            return;
        }
        for f in frames {
            exe.jit_function(f.func.id).relearn();
        }
        if !osr && !unseen {
            f.deopts += 1;
            if f.deopts >= MAX_DEOPTS {
                f.enter_never = true;
                f.native_never = true;
            }
        }
        match kind {
            Kind::Enter => f.enter = None,
            Kind::Osr(at) => {
                let l = f.loops.entry(at).or_default();
                l.code = None;
                l.deopts += u32::from(!unseen);
            }
            Kind::Native(_) => {
                f.native_calls = 0;
                Self::cell(&mut st, root).set(Self::interpreter());
                st.entries.clear(root);
                self.installs.set(self.installs.get() + 1);
            }
        }
    }

    /// What a call enters while there is no native code.
    fn interpreter() -> u64 {
        runtime::j8_interp as *const () as usize as u64
    }

    fn cell(st: &mut State, f: FuncId) -> &Cell<u64> {
        Self::func(st, f).cell.get_or_insert_with(|| Box::new(Cell::new(Self::interpreter())))
    }

    pub(crate) fn native_hot(&self, exe: &j8executor::Executor, a: &mut Scope<'_, '_>, f: FuncId) {
        // Its first call makes its bytecode
        if self.standing_by.get() || exe.jit_function(f).is_empty() {
            return;
        }
        {
            let mut st = self.st.borrow_mut();
            if st.entries.get(f).is_some() || st.is_full(a) {
                return;
            }
            let fs = Self::func(&mut st, f);
            if fs.native_never {
                return;
            }
            fs.native_calls += 1;
            if fs.native_calls < self.threshold {
                return;
            }
        }
        let formals = exe.jit_function(f).params().min(NATIVE_ARGS);
        self.native(exe, a, f, formals);
    }

    /// The native code of `f`, compiling it when there is none.
    fn native(&self, exe: &j8executor::Executor, a: &mut Scope<'_, '_>, f: FuncId, formals: usize) -> Compiled<usize> {
        let r = self.obtain(exe, a, f, Kind::Native(formals));
        let mut st = self.st.borrow_mut();
        match r {
            Compiled::Ready(addr) => {
                let function = exe.jit_function(f);
                st.entries.set(f, Target { code: addr, wraps_this: function.wraps_this(), has_more: function.params() > formals });
                Self::cell(&mut st, f).set(addr as u64);
                st.count(a.mc);
                self.installs.set(self.installs.get() + 1);
            }
            Compiled::Never => Self::func(&mut st, f).native_never = true,
            Compiled::Later => {}
        }
        r
    }

    /// The machine code of `f` entered at `kind`: compiled now, or in the background and then ready some later time.
    fn obtain(&self, exe: &j8executor::Executor, a: &mut Scope<'_, '_>, f: FuncId, kind: Kind) -> Compiled<usize> {
        let key = (f.0, kind);
        {
            let mut st = self.st.borrow_mut();
            // It is asked many times before it is ready
            if let Some(p) = st.pending.get_mut(&key) {
                let Some(made) = p.answer.try_take() else { return Compiled::Later };
                let p = st.pending.remove(&key).expect("it is there");
                drop(st);
                return self.installed(a, f, kind, p.draft, made);
            }
            if st.is_full(a) {
                return Compiled::Later;
            }
        }
        let Some((draft, job)) = self.draft(exe, a, f, kind) else { return Compiled::Never };
        match self.work(move |c| job.compile(c.backend())) {
            Work::Done(made) => self.installed(a, f, kind, draft, made),
            Work::Later(answer) => {
                self.st.borrow_mut().pending.insert(key, Pending { draft, answer });
                Compiled::Later
            }
        }
    }

    /// Has the compiler do `job`: now, or in the background.
    pub(crate) fn work<T: Send + 'static>(&self, job: impl FnOnce(&Compilers) -> T + Send + 'static) -> Work<T> {
        match self.background.as_ref().and_then(|b| b.get_or_init(|| Background::start(self.here.borrow().machine().clone())).as_ref()) {
            Some(b) => b.submit(job).map_or(Work::Done(None), Work::Later),
            None => Work::Done(self.here.borrow_mut().run(job)),
        }
    }

    pub(crate) fn logs(&self) -> bool {
        self.debug.log
    }

    /// Puts the machine code of a WebAssembly function where it can run.
    pub(crate) fn place(&self, code: jellygas::Compiled) -> Result<u64, String> {
        self.st.borrow_mut().installed.place(code)
    }

    /// The WebAssembly functions that are being compiled.
    pub(crate) fn pending_wasm(&self) -> RefMut<'_, BTreeMap<wasm::Asked, wasm::Pending>> {
        RefMut::map(self.st.borrow_mut(), |st| &mut st.pending_wasm)
    }

    /// Builds the graph of `f`, with all that compiling and installing it needs of the realm.
    fn draft(&self, exe: &j8executor::Executor, a: &mut Scope<'_, '_>, f: FuncId, kind: Kind) -> Option<(Draft, Job)> {
        if !HOST {
            return None;
        }
        if self.debug.log {
            std::eprintln!("j8jit: compile {f:?} {kind:?}");
        }
        let start = std::time::Instant::now();
        let (global, scope) = (a.context.global, a.context.script_scope);
        let paths = move |g: bool, i: usize| if g { global.get().props().store_path(i) } else { scope.get().props().store_path(i) };
        let directs = Realm::directs(a);
        let shape = |o: j8framework::JsObject<'_>| o.get().props().shape().map(ShapeKey::from);
        let (nexts, result) = (Realm::nexts(a), shape(a.iter_result(Value::Undefined, false)));
        let realm = Realm { paths: &paths, directs: &directs, global: shape(global), scope: shape(scope), nexts, result };
        // It reads the state, and what it makes is its own until it is done.
        let built = guarded(|| {
            #[cfg(test)]
            self.building.iter().for_each(|see| see(f, kind));
            let st = self.st.borrow();
            let unit = Unit::new(exe, &st.hints, f, kind, realm, self.debug.log);
            let graph = {
                let (source, at) = unit.source()?;
                Graph::build(&source, at)
            };
            Some((graph, unit.into_seen()))
        });
        let (graph, seen) = built??;
        let mut graph = graph.map_err(|e| self.rejected(&e)).ok()?;
        let built = start.elapsed();
        if self.debug.ir {
            std::eprintln!("== {f:?} {kind:?}\n{}", graph.dump());
        }
        #[cfg(test)]
        self.drawn.iter().for_each(|see| see(&mut graph));
        exe.jit_keep(f, &seen.shapes, &seen.codes);
        let mut st = self.st.borrow_mut();
        self.number(&mut st, &mut graph)?;
        let keeping = Self::keeping(exe, &mut st, &graph, f, kind);
        let code = u32::try_from(st.codes.len()).ok()?;
        st.codes.push(Code::default());
        let name = format!("f{} {kind:?} {code}", f.0);
        Some((Draft { code, start, built, unrun: seen.unrun }, Job { graph, name, kind, code, keeping }))
    }

    /// For which calls of `g` the frames are written down; whether `f` is quiet is decided when its native code is built first.
    fn keeping(exe: &j8executor::Executor, st: &mut State, g: &Graph<Js>, f: FuncId, kind: Kind) -> Keeping {
        let mut keeping = Keeping::default();
        let (mut waits, mut callees) = (false, BTreeSet::new());
        for &v in g.blocks().flat_map(|(_, b)| b.insts()) {
            let (constructs, fs) = match &g.inst(v).op {
                Op::Language(JsNode::Call(h, _, fs)) if h.may_wait() => {
                    waits = true;
                    (*h == Helper::Construct, *fs)
                }
                Op::Language(JsNode::CallJit(callee, .., fs)) => {
                    callees.insert(*callee);
                    (false, Some(*fs))
                }
                _ => continue,
            };
            let Some(at) = fs.and_then(|fs| g.state(fs).frames.last()) else { continue };
            if exe.jit_function(at.func.id).call_at(at.pc as usize).is_some_and(|op| (op == j8bytecode::Op::Construct) == constructs) {
                keeping.calls.insert((at.func.id, at.pc));
            }
        }
        if let Kind::Native(_) = kind {
            let quiet = !waits && callees.iter().all(|&c| c == f || st.funcs.get(&c.0).is_some_and(|c| c.quiet == Some(true)));
            let func = Self::func(st, f);
            keeping.quiet = *func.quiet.get_or_insert(quiet);
        }
        keeping.callees = callees.into_iter().filter(|c| st.funcs.get(&c.0).is_some_and(|c| c.quiet == Some(true))).collect();
        keeping
    }

    /// Says where the functions it calls and the globals it loads are.
    fn number(&self, st: &mut State, g: &mut Graph<Js>) -> Option<()> {
        let outer: Vec<V> = g.blocks().flat_map(|(_, b)| b.insts()).copied().filter(|&v| matches!(g.inst(v).op, Op::Language(JsNode::CallJit(..) | JsNode::Global(..)))).collect();
        for v in outer {
            match g.node_mut(v) {
                Some(JsNode::CallJit(f, at, ..)) => *at = core::ptr::from_ref(Self::cell(st, *f)) as usize as u64,
                Some(JsNode::Global(global, at, ..)) => {
                    let cache = Box::new([0u64; 2]);
                    *at = (u32::try_from(st.sites.len()).ok()?, cache.as_ptr() as usize as u64);
                    st.sites.push(Site { global: *global, cache });
                }
                _ => {}
            }
        }
        Some(())
    }

    fn rejected(&self, why: &str) {
        if self.debug.log {
            std::eprintln!("j8jit: not compiled, left to the interpreter: {why}");
        }
    }

    fn installed(&self, a: &Scope<'_, '_>, f: FuncId, kind: Kind, draft: Draft, made: Option<Result<Made, String>>) -> Compiled<usize> {
        let code = made.and_then(|m| m.and_then(|m| self.install(f, kind, draft, m)).map_err(|e| self.rejected(&e)).ok());
        self.st.borrow_mut().count(a.mc);
        code.map_or(Compiled::Never, Compiled::Ready)
    }

    /// Puts compiled code where it can run.
    fn install(&self, f: FuncId, kind: Kind, draft: Draft, made: Made) -> Result<usize, String> {
        let Made { code, states, expanded: Expanded { calls, places, linked } } = made;
        if self.debug.log {
            std::eprintln!("j8jit: {f:?} {kind:?}: {} bytes, build {:?} total {:?}", code.bytes().len(), draft.built, draft.start.elapsed());
        }
        if let Some(dir) = &self.debug.bin {
            let _ = std::fs::write(std::path::Path::new(dir).join(format!("f{}-{kind:?}.bin", f.0)), code.bytes());
        }
        let mut st = self.st.borrow_mut();
        let entry = st.installed.place(code)?;
        let addr = st.installed.start(u64::from(draft.code) << u32::BITS).unwrap_or(entry);
        st.codes[draft.code as usize] = Code { meta: Some(Rc::new(Meta { states, root: f, kind, places, linked, unrun: draft.unrun })), calls };
        usize::try_from(addr).map_err(|e| format!("{e}"))
    }

    fn run_native(&self, e: &mut Entry<'_, '_, '_, '_, '_>, addr: usize) -> Tiered {
        let window = e.window();
        let given = e.function().params().min(e.argc());
        let word = |i: usize| unsafe { (*window.add(i)).bits() };
        let words: [u64; NATIVE_ARGS] = core::array::from_fn(|i| if i < given { word(2 + i) } else { j8framework::ValueBits::UNDEFINED });
        let (callee, this) = (word(0), word(1));
        let run = |ctx: &mut Ctx| {
            ctx.expect_outermost();
            unsafe {
                let f: runtime::NativeFn = core::mem::transmute::<usize, runtime::NativeFn>(addr);
                f(core::ptr::from_mut(ctx), callee, this, words[0], words[1], words[2])
            }
        };
        self.within(e, run).0
    }

    /// Runs the code at `addr`, and says how many steps it took.
    fn run(&self, e: &mut Entry<'_, '_, '_, '_, '_>, addr: usize) -> (Tiered, u64) {
        let window = e.window().cast::<Value<'static>>();
        let header = e.header().cast::<Value<'static>>();
        self.within(e, |ctx| unsafe {
            let f: EntryFn = core::mem::transmute::<usize, EntryFn>(addr);
            f(core::ptr::from_mut(ctx), window, header)
        })
    }

    /// Runs machine code for the frame `e`, and says how many steps it took.
    fn within(&self, e: &mut Entry<'_, '_, '_, '_, '_>, code: impl FnOnce(&mut Ctx) -> u64) -> (Tiered, u64) {
        let depth = e.executor().at_depth(e.depth());
        let mut ctx = Ctx::new(e, self);
        let context = NonNull::from(&mut *ctx).cast();
        let r = e.executor().jit_running(context, true, || code(&mut ctx));
        drop(depth);
        ctx.settle(e.executor());
        self.reach(ctx.epoch);
        let steps = ctx.steps();
        let (resumed, threw) = (core::mem::take(&mut ctx.resumed), ctx.error.take());
        let threw = if resumed { threw } else { (ctx.pending != 0).then(|| threw.unwrap_or(j8framework::Error::Terminated)) };
        self.recycle(ctx);
        if let Some(err) = threw {
            return (Tiered::Threw(err), steps);
        }
        if !resumed {
            let at = e.function().first_return().expect("what returns has an instruction for it");
            e.returned(at, unsafe { runtime::passed(r) });
        }
        (Tiered::Resumed, steps)
    }

    /// Whether `e`'s frame can run native code: a plain call with at most three arguments.
    fn native_entry(e: &Entry<'_, '_, '_, '_, '_>) -> bool {
        let f = e.function();
        f.plain() && !f.class_constructor() && !e.constructing() && f.params() <= 3
    }
}

impl Tier for Jit {
    fn threshold(&self) -> u32 {
        self.threshold
    }

    fn callback<'scope>(&self, exe: &j8executor::Executor<'_>, a: &mut j8framework::Scope<'scope, '_>, callee: Value<'scope>, this: Value<'scope>) -> Option<Callback<'scope>> {
        NativeCallback::prepare(self, exe, a, callee, this)
    }

    fn wasm(&self, f: WasmJitFunction) -> Compiled<u64> {
        self.wasm_code(f)
    }

    fn knows(&self, context: NonNull<()>) -> bool {
        // SAFETY: it is the context that `Ctx::wait` gave
        unsafe { context.cast::<Ctx>().as_ref() }.knows(usize::MAX)
    }

    fn frames<'scope>(&self, a: &mut j8framework::Scope<'scope, '_>, context: NonNull<()>) -> Vec<Vec<DeoptFrame<'scope>>> {
        // SAFETY: as above
        unsafe { context.cast::<Ctx>().as_ref() }.written(self, a)
    }

    fn stand_by(&self, on: bool) {
        self.standing_by.set(on);
        self.installs.set(self.installs.get() + 1);
        let st = self.st.borrow();
        for (&f, func) in &st.funcs {
            if let Some(cell) = &func.cell {
                cell.set(st.entries.get(FuncId(f)).filter(|_| !on).map_or_else(Self::interpreter, |t| t.code as u64));
            }
        }
    }

    fn running(&self, context: NonNull<()>, see: &mut dyn FnMut(WaitsAt) -> ControlFlow<()>) -> ControlFlow<()> {
        // SAFETY: it is the context that runs the code `jit_running` was given
        unsafe { context.cast::<Ctx>().as_ref() }.places().try_for_each(|place| self.waiting(place, &mut *see))
    }

    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        let f = e.function();
        let id = f.id();
        f.tier_word().set(1);
        if !Self::stack_room(e.scope()) || e.function().code().insns.is_empty() {
            return Tiered::Interpret;
        }
        if Self::native_entry(e) {
            let formals = f.params();
            let addr = match self.native_code(id) {
                Some(t) => Some(t.code),
                None if self.may_be_native(id) => match self.native(e.executor(), e.scope(), id, formals) {
                    Compiled::Ready(a) => Some(a),
                    Compiled::Later => return Tiered::Later,
                    Compiled::Never => None,
                },
                None => None,
            };
            if let Some(addr) = addr {
                return self.run_native(e, addr);
            }
        }
        let code = {
            let st = self.st.borrow();
            let fs = st.funcs.get(&id.0);
            if fs.is_some_and(|f| f.enter_never) {
                return Tiered::Interpret;
            }
            fs.and_then(|f| f.enter)
        };
        let addr = match code {
            Some(a) => a,
            None => match self.obtain(e.executor(), e.scope(), id, Kind::Enter) {
                Compiled::Later => return Tiered::Later,
                Compiled::Ready(a) => {
                    Self::func(&mut self.st.borrow_mut(), id).enter = Some(a);
                    a
                }
                Compiled::Never => {
                    Self::func(&mut self.st.borrow_mut(), id).enter_never = true;
                    return Tiered::Interpret;
                }
            },
        };
        self.run(e, addr).0
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        let f = e.function();
        let id = f.id();
        f.tier_word().set(1);
        if !Self::stack_room(e.scope()) {
            return Tiered::Interpret;
        }
        let code = {
            let mut st = self.st.borrow_mut();
            let l = Self::func(&mut st, id).loops.entry(at).or_default();
            if l.declines() {
                return Tiered::Interpret;
            }
            l.code
        };
        let addr = match code {
            Some(a) => a,
            None => match self.obtain(e.executor(), e.scope(), id, Kind::Osr(at)) {
                Compiled::Later => return Tiered::Later,
                Compiled::Ready(a) => {
                    Self::func(&mut self.st.borrow_mut(), id).loops.entry(at).or_default().code = Some(a);
                    a
                }
                Compiled::Never => {
                    Self::func(&mut self.st.borrow_mut(), id).loops.entry(at).or_default().never = true;
                    return Tiered::Interpret;
                }
            },
        };
        let (r, steps) = self.run(e, addr);
        Self::func(&mut self.st.borrow_mut(), id).loops.entry(at).or_default().ran(steps);
        r
    }
}

unsafe impl Send for Jit {}

#[cfg(test)]
#[path = "../tests/unit/js.rs"]
mod tests;
