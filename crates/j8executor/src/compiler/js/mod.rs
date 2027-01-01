//! JS ⇒ the instruction set of Discussion #153: three-address code, no accumulator.
//!
//! Destination-driven: `expr(e, dst)` leaves the value of `e` in `dst`, `value(e)` in a register of its choice,
//! `effect(e)` nowhere. Contexts live in registers like everything else: entering a scope with a context puts the new
//! context in a register, leaving it just stops using that register, and a closure's context is read with `ctx.of`.
//!
//! Calls use the Lua window: the callee in `base`, the receiver in `base + 1`, the arguments after them.
//!
//! The scope analysis (`crate::compiler::scope`), the completion rewriter, the module layout and the function flavors live
//! beside it in the crate.

mod call;
mod class;
mod expr;
mod func;
mod iter;
mod names;
mod pattern;
mod stmt;

use alloc::sync::Arc;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use j8bytecode::{CatchPrediction, Code, Constant, Context, ContextVariable, Function, FunctionKind, Op, Runtime, ScopeInfo, ScopeType, Unit, VariableMode, VariableRole};
use j8framework::{CodeKind, Error, ModuleInfo, Source};
use oxc_allocator::Allocator;
use oxc_ast::ast::{Directive, Statement};
use oxc_ast::builder::AstBuilder;
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::SemanticBuilder;
use oxc_span::{SourceType, Span};

use crate::compiler::class_info::ClassInfo;
use crate::compiler::emit::{Emitter, JumpTable, Label, Overflow, Reg};
use crate::compiler::eval::EvalCaller;
use crate::compiler::flavor::Flavor;
use crate::compiler::layout::{Layout, ModuleName};
use crate::compiler::lazy::{Around, Deferred, Outside, Program};
use crate::compiler::names::{Named, Names};
use crate::compiler::nesting::Nesting;
use crate::compiler::redeclare::Redeclarations;
use crate::compiler::scope::{Decls, Disposes, Key, Resolver};
use crate::compiler::wording::token_after;

/// Whether to keep what a debugger needs: statement positions and local names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DebugInfo {
    #[default]
    Omit,
    Record,
}

/// Compiling a source into a unit of code.
pub trait Compile: Sized {
    fn compile(src: &Source<'_>, kind: CodeKind, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_direct(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_eval(src: &Source<'_>, kind: CodeKind, hidden: bool, debug: DebugInfo) -> Result<Self, Error>;

    fn compile_module(src: &Source<'_>, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error>;
}

/// The completion tokens of a `finally`: what to do once it has run.
const COMPLETION_NORMAL: i32 = j8bytecode::ContinuationToken::FALLTHROUGH;
const COMPLETION_THROW: i32 = j8bytecode::ContinuationToken::RETHROW;
const COMPLETION_RETURN: i32 = 1;
/// `COMPLETION_ROUTE + n`: the `n`-th break or continue that left through the `finally`.
const COMPLETION_ROUTE: i32 = 2;

/// The resume modes `InlineGeneratorGetResumeMode` answers.
const RESUME_NEXT: i32 = 0;
const RESUME_RETURN: i32 = 1;
const RESUME_THROW: i32 = 2;

/// Where a declared name lives.
#[derive(Clone, Copy)]
pub(super) enum Binding {
    Reg(Reg),
    Context(u32),
    Import(i32),
}

pub(super) struct Bound<'a> {
    pub name: &'a str,
    pub binding: Binding,
    pub constant: bool,
    /// The source position from which the binding is initialized: reads before it check for the hole.
    pub ready: Option<u32>,
    pub self_name: bool,
}

impl<'a> Named<'a> for Bound<'a> {
    fn name(&self) -> &'a str {
        self.name
    }
}

/// One scope.
pub(super) struct Level<'a> {
    /// The frame it belongs to; `usize::MAX` for the module scope, which is the module function's own context.
    func: usize,
    pub names: Names<'a, Bound<'a>>,
    /// The register holding the scope's context, when it has one.
    pub context: Option<Reg>,
    /// The pool index of its `ScopeInfo`, when it has a context.
    scope: Option<u16>,
    /// Names not found here are looked up dynamically (`with`, sloppy direct eval).
    pub dynamic: bool,
    mark: u32,
    /// A `switch` scope: every read checks the hole, the cases may run in any order.
    switch: bool,
    locals: usize,
    /// The class whose scope it is.
    pub class: Option<Arc<ClassInfo>>,
    /// It and the scopes around it, for the functions put off, once there is one.
    pub saved: Option<Arc<Outside>>,
}

#[derive(Clone, Copy)]
pub(super) struct Resolved<'a> {
    pub place: Place<'a>,
    pub constant: bool,
    /// `(ready, always)`: reads before `ready`, or every read when `always`, check for the hole.
    pub tdz: Option<(u32, bool)>,
}

impl Resolved<'_> {
    fn needs_check(&self, pos: u32) -> bool {
        match self.tdz {
            Some((ready, always)) => always || pos < ready,
            None => false,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Place<'a> {
    Reg(Reg),
    /// Slot `slot` of the context `depth` hops out from the innermost one.
    Context {
        depth: u32,
        slot: u32,
    },
    Global(&'a str),
    Import(i32),
    Lookup(&'a str),
}

/// A break / continue target.
struct Jump<'a> {
    label: Option<&'a str>,
    breakable: bool,
    continuable: bool,
    breaks: Label,
    continues: Label,
}

#[derive(Clone, Copy)]
struct Route<'a> {
    span: Span,
    label: Option<&'a str>,
    cont: bool,
}

struct Finally<'a> {
    /// The completion token: `COMPLETION_*`.
    token: Reg,
    /// The thrown or returned value.
    value: Reg,
    entry: Label,
    routes: Vec<Route<'a>>,
}

enum Control<'a> {
    Jump(Jump<'a>),
    Handler,
    Finally(Finally<'a>),
    /// An iterator record (`iter`, `iter + 1` its `next`, `iter + 2` done) to close when control leaves.
    Iterator(Reg),
}

enum Exit {
    Jump(usize),
    Finally(usize),
    Function,
}

/// The state of a function being compiled.
#[expect(clippy::struct_excessive_bools, reason = "state of a function being compiled: several unrelated flags")]
struct Frame<'a> {
    index: usize,
    e: Emitter,
    name: Box<str>,
    flavor: Flavor,
    default_constructor: bool,
    length: u16,
    scope: Option<ScopeInfo>,
    /// The context the function's closure was created in (`ctx.of r0`).
    outer: Reg,
    controls: Vec<Control<'a>>,
    label: Option<&'a str>,
    completion: Option<Reg>,
    generator: Option<Reg>,
    /// What the innermost scope with `using` has to dispose of
    disposables: Option<Reg>,
    suspends: u32,
    resume_table: Option<JumpTable>,
    home: Option<&'static str>,
    eval_caller: EvalCaller,
    async_generator: bool,
    strict: bool,
    functions: Vec<(&'a oxc_ast::ast::Function<'a>, Binding)>,
    annexb: Vec<u32>,
    /// Of the `var`s they are as well, those a script or an eval declares if it can: whether it did.
    hoists: Vec<(&'a str, Reg)>,
    var_level: Option<usize>,
    eval: bool,
    /// An eval in it declares its `var`s there
    dynamic: bool,
    prologue: bool,
    eval_parameter_scope: Option<u16>,
    simple_params: bool,
    param_dead_zone: u16,
    param_names: Vec<(&'a str, u16)>,
}

impl Frame<'_> {
    /// A frame whose code starts by reading its closure's context.
    fn new(index: usize, name: &str, flavor: Flavor, formals: u16, strict: bool, long: bool) -> Self {
        let mut e = Emitter::new(formals, 0, long);
        let outer = e.temp();
        e.op(Op::ContextOf, outer, Reg::CALLEE, 0);
        Self {
            index,
            e,
            name: name.into(),
            flavor,
            default_constructor: false,
            length: 0,
            scope: None,
            outer,
            controls: Vec::new(),
            label: None,
            completion: None,
            generator: None,
            disposables: None,
            suspends: 0,
            resume_table: None,
            home: None,
            eval_caller: EvalCaller::Script,
            async_generator: false,
            strict,
            functions: Vec::new(),
            annexb: Vec::new(),
            hoists: Vec::new(),
            var_level: None,
            eval: false,
            dynamic: false,
            prologue: false,
            eval_parameter_scope: None,
            simple_params: false,
            param_dead_zone: 0,
            param_names: Vec::new(),
        }
    }

    fn finish(self, source: Option<Span>, origin: u32) -> Result<Function, Overflow> {
        let mut code = self.e.finish()?;
        code.positions.iter_mut().for_each(|p| p.source = p.source.wrapping_add(origin));
        Ok(Function {
            name: self.name,
            kind: self.flavor.v8_kind(self.default_constructor),
            strict: self.strict,
            length: self.length,
            scope: self.scope,
            source: source.map(|s| origin.wrapping_add(s.start)..origin.wrapping_add(s.end)),
            code,
        })
    }
}

pub(crate) struct Compiler<'a, 's> {
    pub(super) src: &'s Source<'s>,
    alloc: &'a Allocator,
    used: HashSet<Key>,
    class_depth: u32,
    captured: HashSet<Key>,
    pub(super) unit: Vec<Function>,
    frames: Vec<Frame<'a>>,
    pub(super) levels: Vec<Level<'a>>,
    /// The nullish exits of the optional chains being compiled.
    chains: Vec<Label>,
    eval_fns: HashSet<u32>,
    split: HashSet<u32>,
    pub(super) eval_this: HashSet<Key>,
    suspends: HashMap<u32, u32>,
    completion_assign: HashSet<u32>,
    completion_reset: HashSet<u32>,
    /// The symbols assigned in exactly one place.
    written_once: HashSet<oxc_syntax::symbol::SymbolId>,
    for_init_text: Option<&'a str>,
    pub(super) next_home: Option<&'static str>,
    next_source: Option<Span>,
    pub(super) hidden: bool,
    debug: DebugInfo,
    /// Every branch goes through `jl`: set when a function's branches outgrew 16 bits.
    long: bool,
    /// A function's branches outgrew 16 bits: compile the unit again in long mode.
    pub(super) overflow: bool,
    /// Functions may be put off (`Compiler::defer`), those that are go to `later`.
    pub(super) lazy: bool,
    pub(super) later: Vec<Arc<Deferred>>,
    /// Where the text begins in that of the script.
    pub(super) origin: u32,
    pub(super) module: bool,
    /// What is around the function that was put off.
    pub(super) around: Around,
    /// Where the function begins that is called where it is written.
    pub(super) called_here: Option<u32>,
}

/// Placeholder for a function whose code is still being compiled.
fn pending() -> Function {
    Function { name: "".into(), kind: FunctionKind::NormalFunction, strict: false, length: 0, scope: None, source: None, code: Code::default() }
}

impl<'a, 's> Compiler<'a, 's> {
    pub(super) fn new(src: &'s Source<'s>, alloc: &'a Allocator, r: Resolver<'a>, hidden: bool, debug: DebugInfo, long: bool) -> Self {
        let Resolver { captured, used, eval_fns, eval_this, split, suspends, written_once, .. } = r;
        Self {
            src,
            alloc,
            used,
            class_depth: 0,
            captured,
            unit: Vec::new(),
            frames: Vec::new(),
            levels: Vec::new(),
            chains: Vec::new(),
            eval_fns,
            eval_this,
            split,
            suspends,
            completion_assign: HashSet::default(),
            completion_reset: HashSet::default(),
            written_once,
            for_init_text: None,
            next_home: None,
            next_source: None,
            hidden,
            debug,
            long,
            overflow: false,
            lazy: false,
            later: Vec::new(),
            origin: 0,
            module: false,
            around: Around::default(),
            called_here: None,
        }
    }
}

impl Compile for Unit {
    fn compile(src: &Source<'_>, kind: CodeKind, debug: DebugInfo) -> Result<Self, Error> {
        Compiler::compile_script(src, kind, None, false, debug, EvalCaller::default(), false).map(|c| c.unit)
    }

    fn compile_direct(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo) -> Result<Self, Error> {
        compile_direct_unit(src, strict, hidden, debug, &[], EvalCaller::default())
    }

    fn compile_eval(src: &Source<'_>, kind: CodeKind, hidden: bool, debug: DebugInfo) -> Result<Self, Error> {
        Compiler::compile_script(src, kind, None, hidden, debug, EvalCaller::default(), false).map(|c| c.unit)
    }

    fn compile_module(src: &Source<'_>, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error> {
        Compiler::compile_module(src, debug, false).map(|(c, info)| (c.unit, info))
    }
}

/// A direct eval: `parameters` are the caller's parameter bindings a sloppy eval shares, `caller` what it may refer to.
pub fn compile_direct_unit(src: &Source<'_>, strict: bool, hidden: bool, debug: DebugInfo, parameters: &[ContextVariable], caller: EvalCaller) -> Result<Unit, Error> {
    Compiler::compile_script(src, if strict { CodeKind::StrictEval } else { CodeKind::Eval }, Some(parameters), hidden, debug, caller, false).map(|c| c.unit)
}

/// Code that nests no deeper is compiled on the stack of the caller.
pub(crate) const LEVELS_HERE: usize = 100;

/// Code that nests deeper is refused.
pub(crate) const MAX_LEVELS: usize = 20_000;

/// As `MAX_LEVELS`, for text whose nesting is not known well: a large program may seem to nest this deeply.
const MAX_LOOSE_LEVELS: usize = 200_000;

/// The most native stack one level takes in the parser and in what follows it, with room to spare.
const STACK_PER_LEVEL: usize = if cfg!(debug_assertions) { 64 << 10 } else { 8 << 10 };

const STACK_BASE: usize = 1 << 20;

impl Compiler<'_, '_> {
    /// A script, or the code of an indirect / direct eval.
    pub(crate) fn compile_script(
        src: &Source<'_>,
        kind: CodeKind,
        direct_parameters: Option<&[ContextVariable]>,
        hidden: bool,
        debug: DebugInfo,
        caller: EvalCaller,
        lazy: bool,
    ) -> Result<Program, Error> {
        Self::with_stack_for(src, || Self::short_or_long(src, |long| Self::script_once(src, kind, direct_parameters, hidden, debug, caller, lazy, long)))
    }

    /// What `compile` makes with short branches, or with long ones when a function outgrew the short.
    pub(super) fn short_or_long<R>(src: &Source<'_>, compile: impl Fn(bool) -> Result<Option<R>, Error>) -> Result<R, Error> {
        match compile(false)? {
            Some(done) => Ok(done),
            None => compile(true)?.ok_or_else(|| src.unsupported(0, "a function whose branches outgrow 32 bits")),
        }
    }

    /// Runs `compile` with the native stack the nesting of `src` may take: here when it is little, else on a thread of its own.
    pub(super) fn with_stack_for<R: Send>(src: &Source<'_>, compile: impl FnOnce() -> Result<R, Error> + Send) -> Result<R, Error> {
        let levels = match Nesting::of(src.text) {
            Nesting::Known(n) | Nesting::Loose(n) if n <= LEVELS_HERE => return compile(),
            Nesting::Known(n) if n <= MAX_LEVELS => n,
            Nesting::Loose(n) if n <= MAX_LOOSE_LEVELS => n,
            Nesting::Known(_) | Nesting::Loose(_) => return Err(Error::Range(format!("{}: the code nests too deeply", src.file))),
        };
        std::thread::scope(|s| {
            let run = std::thread::Builder::new().stack_size(STACK_BASE + levels * STACK_PER_LEVEL).spawn_scoped(s, compile);
            let run = run.map_err(|e| Error::Range(format!("{}: no stack for code that nests {levels} levels: {e}", src.file)))?;
            run.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn script_once(
        src: &Source<'_>,
        kind: CodeKind,
        direct_parameters: Option<&[ContextVariable]>,
        hidden: bool,
        debug: DebugInfo,
        caller: EvalCaller,
        lazy: bool,
        long: bool,
    ) -> Result<Option<Program>, Error> {
        let allocator = Allocator::default();
        let options = ParseOptions { parse_regular_expression: true, ..ParseOptions::default() };
        let ret = Parser::new(&allocator, src.text, SourceType::script()).with_options(options).parse();
        if let Some(d) = ret.diagnostics.iter().find(|d| ret.fatal_error || !caller.in_function() || d.message != "Unexpected new.target expression") {
            return Err(Error::Syntax(format!("{}: {d}", src.file)));
        }
        let mut program = ret.program;
        if kind == CodeKind::StrictEval {
            // It inherits strictness, early errors included
            let strict = Directive::new_use_strict(&AstBuilder::from_program(&allocator, &program));
            program.directives.push(strict);
        }
        let program = &program;
        let checked = SemanticBuilder::new().with_build_nodes(caller.has_home()).with_check_syntax_error(true).build(program);
        caller.check(src.file, program, &checked)?;
        let scoping = checked.semantic.scoping();
        let eval_scopes: HashSet<oxc_syntax::scope::ScopeId> = scoping.scope_descendants_from_root().filter(|&id| scoping.scope_flags(id).contains_direct_eval()).collect();
        let strict = Flavor::use_strict(&program.directives);
        let local = (kind != CodeKind::Script).then(|| Decls::eval_local(&program.body, strict));
        let mut r = Resolver::script(&program.body, Decls::TOP_THIS, &allocator, local.as_ref(), (strict, debug), eval_scopes, None);
        r.written_once = Self::written_once(scoping);
        let mut c = Compiler::new(src, &allocator, r, hidden, debug, long);
        c.lazy = lazy && debug == DebugInfo::Omit;
        c.script(program, local.as_ref(), strict, direct_parameters, caller)?;
        Ok((!c.overflow).then(|| c.compiled()))
    }

    /// The symbols with exactly one write reference.
    pub(super) fn written_once(scoping: &oxc_semantic::Scoping) -> HashSet<oxc_syntax::symbol::SymbolId> {
        scoping.symbol_ids().filter(|&id| scoping.get_resolved_references(id).filter(|r| r.is_write()).count() == 1).collect()
    }

    pub(crate) fn compile_module(src: &Source<'_>, debug: DebugInfo, lazy: bool) -> Result<(Program, ModuleInfo), Error> {
        Self::with_stack_for(src, || Self::short_or_long(src, |long| Self::module_once(src, debug, lazy, long)))
    }

    fn module_once(src: &Source<'_>, debug: DebugInfo, lazy: bool, long: bool) -> Result<Option<(Program, ModuleInfo)>, Error> {
        let allocator = Allocator::default();
        let options = ParseOptions { parse_regular_expression: true, ..ParseOptions::default() };
        let ret = Parser::new(&allocator, src.text, SourceType::mjs()).with_options(options).parse();
        if let Some(d) = ret.diagnostics.first() {
            return Err(Error::Syntax(format!("{}: {d}", src.file)));
        }
        let program = &ret.program;
        let checked = SemanticBuilder::new().with_check_syntax_error(true).build(program);
        if let Some(d) = checked.diagnostics.errors().find(|d| !Redeclarations::is_about(&d.message)) {
            return Err(Error::Syntax(format!("{}: {d}", src.file)));
        }
        Redeclarations::check(src.file, program, &checked)?;
        let scoping = checked.semantic.scoping();
        let eval_scopes: HashSet<oxc_syntax::scope::ScopeId> = scoping.scope_descendants_from_root().filter(|&id| scoping.scope_flags(id).contains_direct_eval()).collect();
        let (names, info) = Layout::of(src, program)?;
        let order: Vec<&str> = names.iter().map(|&(n, _)| n).collect();
        let mut r = Resolver::script(&program.body, Decls::TOP_THIS, &allocator, None, (true, debug), eval_scopes, Some(&[order]));
        r.written_once = Self::written_once(scoping);
        let suspend_count = r.suspend_count;
        let mut c = Compiler::new(src, &allocator, r, false, debug, long);
        (c.lazy, c.module) = (lazy && debug == DebugInfo::Omit, true);
        let bound = names
            .iter()
            .map(|&(name, n)| match n {
                ModuleName::Slot { slot, lexical, constant } => {
                    Bound { name, binding: Binding::Context(Context::MIN_SLOTS + u32::from(slot)), constant, ready: lexical.then_some(u32::MAX), self_name: false }
                }
                ModuleName::Import(i) => Bound { name, binding: Binding::Import(-1 - i32::from(i)), constant: true, ready: None, self_name: false },
            })
            .collect();
        c.levels.push(Level { func: usize::MAX, names: bound, context: None, scope: None, dynamic: false, mark: 0, switch: false, locals: usize::MAX, class: None, saved: None });
        // Keep names in slot order so direct eval can resolve the same bindings as module code.
        let variables = names
            .iter()
            .filter_map(|&(name, binding)| match binding {
                ModuleName::Slot { lexical, constant, .. } => {
                    let mode = if constant {
                        VariableMode::Const
                    } else if lexical {
                        VariableMode::Let
                    } else {
                        VariableMode::Var
                    };
                    Some(ContextVariable { name: name.into(), mode, role: VariableRole::Local })
                }
                ModuleName::Import(_) => None,
            })
            .collect();
        let scope = ScopeInfo { scope_type: Some(ScopeType::ModuleScope), variables, has_extension: false };
        c.module_body(program, suspend_count, scope)?;
        Ok((!c.overflow).then(|| (c.compiled(), ModuleInfo { top_level_await: suspend_count > 0, ..info })))
    }
}

impl<'a> Compiler<'a, '_> {
    fn unsupported(&self, span: Span, what: &str) -> Error {
        self.src.unsupported(span.start, what)
    }

    fn frame(&mut self) -> &mut Frame<'a> {
        self.frames.last_mut().expect("inside a function")
    }

    fn e(&mut self) -> &mut Emitter {
        &mut self.frame().e
    }

    /// Starts compiling a function: reserves its index in the unit.
    fn open_function(&mut self) -> usize {
        self.unit.push(pending());
        self.unit.len() - 1
    }

    /// Finishes the innermost frame into its reserved index.
    fn close_function(&mut self, source: Option<Span>) -> Result<u32, Error> {
        let f = self.frames.pop().expect("the function's frame");
        let index = f.index;
        match f.finish(source, self.origin) {
            Ok(function) => self.unit[index] = function,
            Err(Overflow::Branches) => self.overflow = true,
            Err(Overflow::Limits) => return Err(self.unsupported(source.unwrap_or_default(), "a function with more than 65536 registers or constants")),
        }
        Ok(u32::try_from(index).expect("fewer than 2^32 functions"))
    }

    pub(super) fn compiled(self) -> Program {
        Program { unit: Unit { functions: self.unit }, later: self.later }
    }

    pub(super) fn strict_here(&self) -> bool {
        self.strict() || self.class_depth > 0
    }

    fn strict(&self) -> bool {
        self.frames.last().map_or(self.around.strict, |f| f.strict)
    }

    pub(super) fn eval_caller(&self) -> EvalCaller {
        self.frames.last().map_or(self.around.caller, |f| f.eval_caller)
    }

    /// The name of the home object that `super` refers to in an arrow function here.
    pub(super) fn home(&self) -> Option<&'static str> {
        self.frames.last().map_or(self.around.home, |f| f.home)
    }

    fn function_can_eval(&self, span: Span) -> bool {
        self.eval_this.contains(&Decls::this_key(span))
    }

    fn eval_parameter_scope(&self) -> Option<u16> {
        self.frames.last().and_then(|f| f.eval_parameter_scope)
    }

    // ---- registers and the pool ----

    fn temp(&mut self) -> Reg {
        self.e().temp()
    }

    fn temps(&mut self, n: u16) -> Reg {
        self.e().temps(n)
    }

    fn mark(&mut self) -> u32 {
        self.e().mark()
    }

    /// Releases `r` and every temporary allocated after it.
    fn release(&mut self, r: Reg) {
        self.e().release_to(u32::from(r.0));
    }

    fn release_to(&mut self, mark: u32) {
        self.e().release_to(mark);
    }

    fn constant(&mut self, c: Constant) -> u16 {
        self.e().constant(c)
    }

    fn name(&mut self, s: &str) -> u16 {
        self.e().name(s)
    }

    // ---- instructions ----

    fn op(&mut self, op: Op, d: Reg, a: Reg, b: Reg) {
        self.e().op(op, d, a, b.0);
    }

    /// `I` / `R` with a non-register third field: an immediate, a pool index or a count.
    fn op_n(&mut self, op: Op, d: Reg, a: Reg, n: u16) {
        self.e().op(op, d, a, n);
    }

    /// `U` with a pool index.
    fn op_k(&mut self, op: Op, d: Reg, k: u16) {
        self.e().wide(op, d, u32::from(k));
    }

    /// A small constant as the bits of a 16-bit immediate field.
    fn imm(v: i32) -> u16 {
        i16::try_from(v).expect("a 16-bit immediate").cast_unsigned()
    }

    fn mov(&mut self, d: Reg, a: Reg) {
        self.e().mov(d, a);
    }

    fn undefined(&mut self, d: Reg) {
        self.e().wide(Op::LoadUndefined, d, 0);
    }

    fn null(&mut self, d: Reg) {
        self.e().wide(Op::LoadNull, d, 0);
    }

    fn hole(&mut self, d: Reg) {
        self.e().wide(Op::LoadHole, d, 0);
    }

    fn boolean(&mut self, d: Reg, b: bool) {
        self.e().wide(if b { Op::LoadTrue } else { Op::LoadFalse }, d, 0);
    }

    fn int(&mut self, d: Reg, v: i32) {
        self.e().wide(Op::LoadInt, d, v.cast_unsigned());
    }

    fn number(&mut self, d: Reg, v: f64) {
        #[expect(clippy::cast_possible_truncation, reason = "checked to round-trip exactly")]
        let i = v as i32;
        if f64::from(i).to_bits() == v.to_bits() {
            self.int(d, i);
        } else {
            let k = self.constant(Constant::Number(v));
            self.op_k(Op::LoadConst, d, k);
        }
    }

    fn string(&mut self, d: Reg, s: &str) {
        let k = self.name(s);
        self.op_k(Op::LoadConst, d, k);
    }

    fn load_const(&mut self, d: Reg, k: u16) {
        self.op_k(Op::LoadConst, d, k);
    }

    /// Runtime function `f` with `argc` arguments from `base`; the result is in `base`.
    fn runtime(&mut self, f: Runtime, base: Reg, argc: u16) {
        self.e().op3(Op::CallRuntime, f as u16, argc, base.0);
    }

    /// Runtime function `f` with no arguments, for its effect (it throws).
    fn runtime0(&mut self, f: Runtime) {
        let base = self.temp();
        self.runtime(f, base, 0);
        self.release(base);
    }

    /// Runtime function `f` with the arguments copied from `args`; the result is in `d`.
    fn runtime_with(&mut self, f: Runtime, args: &[Reg], d: Reg) {
        let n = u16::try_from(args.len()).expect("a handful of arguments");
        let base = self.temps(n.max(1));
        for (i, &a) in (0u16..).zip(args) {
            self.mov(base.offset(i), a);
        }
        self.runtime(f, base, n);
        self.mov(d, base);
        self.release(base);
    }

    /// `d = base(base + 1, base + 2…)` with `argc` arguments. The window must be the topmost live registers: the
    /// callee's frame starts at `base`, so everything from `base` up is dead after the call.
    fn call_window(&mut self, d: Reg, base: Reg, argc: u16) {
        self.e().op3(Op::Call, d.0, argc, base.0);
    }

    /// `d = callee.call(receiver, args…)` through a fresh window; no receiver is `undefined`.
    fn call_with(&mut self, d: Reg, callee: Reg, receiver: Option<Reg>, args: &[Reg]) {
        let n = u16::try_from(args.len()).expect("a handful of arguments");
        let w = self.temps(n + 2);
        self.mov(w, callee);
        match receiver {
            Some(r) => self.mov(w.offset(1), r),
            None => self.undefined(w.offset(1)),
        }
        for (i, &a) in (2u16..).zip(args) {
            self.mov(w.offset(i), a);
        }
        self.call_window(d, w, n);
        self.release(w);
    }

    fn get_named(&mut self, d: Reg, obj: Reg, name: &str) {
        let k = self.name(name);
        self.op_n(Op::GetNamed, d, obj, k);
    }

    /// `obj.name = value`, strict or sloppy as the code around it.
    fn set_named(&mut self, value: Reg, obj: Reg, name: &str) {
        let k = self.name(name);
        let op = if self.strict_here() { Op::SetNamed } else { Op::SetNamedSloppy };
        self.op_n(op, value, obj, k);
    }

    /// `obj[key] = value`, strict or sloppy as the code around it.
    fn set_keyed(&mut self, value: Reg, obj: Reg, key: Reg) {
        let op = if self.strict_here() { Op::SetKeyed } else { Op::SetKeyedSloppy };
        self.op(op, value, obj, key);
    }

    fn define_named(&mut self, value: Reg, obj: Reg, name: &str) {
        let k = self.name(name);
        self.op_n(Op::DefineNamed, value, obj, k);
    }

    /// A dynamically scoped access to `name`, looked up from the innermost context: `op d, ctx, #name`.
    fn lookup_op(&mut self, op: Op, d: Reg, name: &str) {
        let k = self.name(name);
        let ctx = self.context();
        self.op_n(op, d, ctx, k);
    }

    /// `B` with one register: `jt`, `jf`, `jundef`, `jnullish`, `jreceiver`…
    fn branch_if(&mut self, op: Op, a: Reg, label: &mut Label) {
        self.e().branch(op, a.0, 0, label);
    }

    fn jump(&mut self, label: &mut Label) {
        self.e().jump(label);
    }

    fn bind(&mut self, label: &mut Label) {
        self.e().bind(label);
    }

    fn at(&mut self, pos: u32) {
        self.e().at(pos);
    }

    /// Where the operator behind an operand that ends at `end` is.
    fn operator(&self, end: u32) -> u32 {
        token_after(self.src.text, end, false)
    }

    /// The next instruction applies the operator behind an operand that ends at `end`.
    fn at_operator(&mut self, end: u32) {
        let at = self.operator(end);
        self.at(at);
    }

    fn throw_type_error(&mut self, message: &str) {
        let k = self.name(message);
        let arg = self.temp();
        self.load_const(arg, k);
        self.runtime(Runtime::ThrowTypeError, arg, 1);
        self.release(arg);
    }

    fn throw_const_assign(&mut self) {
        self.runtime0(Runtime::ThrowConstAssignError);
    }

    /// The register holding the innermost context.
    fn context(&self) -> Reg {
        let cur = self.frames.len() - 1;
        let f = self.frames.last().expect("inside a function");
        self.levels.iter().rev().take_while(|l| l.func == cur).find_map(|l| l.context).unwrap_or(f.outer)
    }

    /// `d = ` a closure of function `index` in the innermost context.
    fn closure(&mut self, d: Reg, index: u32) {
        let k = self.constant(Constant::Function(index));
        let ctx = self.context();
        self.op_n(Op::NewClosure, d, ctx, k);
    }

    fn statements(&mut self, stmts: &'a [Statement<'a>]) -> Result<(), Error> {
        self.disposing(Disposes::of(stmts), |c| stmts.iter().try_for_each(|s| c.statement(s)))
    }

    /// Runs `body`, whose `using` declarations are of the scope at hand, and disposes of their values on every way out of it.
    fn disposing(&mut self, how: Option<Disposes>, body: impl FnOnce(&mut Self) -> Result<(), Error>) -> Result<(), Error> {
        let Some(how) = how else { return body(self) };
        let stack = self.temp();
        self.runtime_with(Runtime::DisposeStack, &[], stack);
        let outer = self.frame().disposables.replace(stack);
        let prediction = if how == Disposes::Async { CatchPrediction::AsyncAwait } else { CatchPrediction::Uncaught };
        self.try_finally(prediction, body, |c, token| {
            let promise = c.temp();
            c.on_completion(token, COMPLETION_THROW, |c| {
                c.runtime_with(Runtime::DisposeFailed, &[stack, token.offset(1)], promise);
                Ok(())
            })?;
            if how == Disposes::Sync {
                c.runtime_with(Runtime::DisposeNext, &[stack], promise);
            } else {
                let header = c.e().loop_header();
                let mut end = Label::default();
                c.runtime_with(Runtime::DisposeNext, &[stack], promise);
                c.branch_if(Op::JumpIfUndefined, promise, &mut end);
                c.try_catch(
                    prediction,
                    |c| {
                        c.await_value(promise, promise);
                        Ok(())
                    },
                    |c, reason| {
                        c.runtime_with(Runtime::DisposeFailed, &[stack, reason], promise);
                        Ok(())
                    },
                )?;
                c.e().branch_back(Op::JumpLoop, 0, 0, header);
                c.bind(&mut end);
            }
            c.release(promise);
            Ok(())
        })?;
        self.frame().disposables = outer;
        self.release(stack);
        Ok(())
    }

    /// The value in `v` is of a `using` or `await using` declaration of the scope at hand.
    fn add_disposable(&mut self, v: Reg, how: Disposes) {
        let stack = self.frame().disposables.expect("in a scope that disposes");
        let asynchronous = self.temp();
        self.boolean(asynchronous, how == Disposes::Async);
        self.runtime_with(Runtime::DisposeAdd, &[stack, v, asynchronous], asynchronous);
        self.release(asynchronous);
    }
}

#[cfg(test)]
mod tests {
    use j8bytecode::{Asm, Unit};
    use j8framework::{CodeKind, Source};

    use super::Compiler;
    use super::DebugInfo;
    use crate::compiler::eval::EvalCaller;

    fn compile(text: &str) -> Unit {
        let src = Source { text, file: "test.js" };
        Compiler::compile_script(&src, CodeKind::Script, None, false, DebugInfo::Omit, EvalCaller::default(), false).expect("compiles").unit
    }

    fn listing(unit: &Unit, f: usize) -> String {
        Asm::print(&unit.functions[f].code.insns).expect("valid instructions")
    }

    #[test]
    fn three_address_arithmetic() {
        let unit = compile("function f(a, b) { return a + b * 2; }");
        let text = listing(&unit, 1);
        println!("{text}");
        assert!(text.contains("mul"), "{text}");
        assert!(text.contains("add"), "{text}");
        assert!(text.contains("ret"), "{text}");
    }

    /// Prints the code of the script in `J8_LIST` (a file path or the source itself): a debugging aid.
    #[test]
    #[ignore = "a debugging aid: J8_LIST=<file or source> cargo test -p j8executor list -- --ignored --nocapture"]
    fn list() {
        let Some(arg) = std::env::var_os("J8_LIST") else { return };
        let arg = arg.to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&arg).unwrap_or(arg);
        let unit = compile(&text);
        for (i, f) in unit.functions.iter().enumerate() {
            println!("== {i} {} params={} registers={} handlers={:?}", f.name, f.code.params, f.code.registers, f.code.handlers);
            for (k, c) in f.code.constants.iter().enumerate() {
                println!("  #{k} {c:?}");
            }
            println!("{}", Asm::print(&f.code.insns).expect("valid instructions"));
        }
    }

    #[test]
    fn samples_print() {
        for text in [
            "function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }",
            "function g(o) { return o.x.y(1, 2); }",
            "function* h() { yield 1; }",
            "async function k(p) { return await p; }",
            "class A { #x = 1; m() { return this.#x; } }",
            "try { f(); } catch (e) { g(e); } finally { h(); }",
            "for (const [a, b] of m) print(a, b);",
        ] {
            let unit = compile(text);
            for (i, f) in unit.functions.iter().enumerate() {
                println!("== {text} :: {i} {}\n{}", f.name, Asm::print(&f.code.insns).expect("valid instructions"));
            }
        }
    }

    /// Compiles every script of test262's `language` and `built-ins` directories: the compiler must not panic and must
    /// emit only well-formed instructions.
    #[test]
    #[ignore = "walks test262; run with --ignored"]
    fn test262_compiles() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "js") && !p.to_string_lossy().contains("_FIXTURE") {
                    out.push(p);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/test262/test");
        let mut files = Vec::new();
        walk(&root.join("language"), &mut files);
        walk(&root.join("built-ins"), &mut files);
        let (mut panics, mut bad) = (Vec::new(), 0usize);
        for p in &files {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            if text.contains("flags: [module]") || text.contains("flags: [raw, module]") {
                continue;
            }
            let src = Source { text: &text, file: "t.js" };
            let new = std::panic::catch_unwind(|| Compiler::compile_script(&src, CodeKind::Script, None, false, DebugInfo::Omit, EvalCaller::default(), false));
            match new {
                Err(_) => panics.push(p.clone()),
                Ok(Ok(unit)) => bad += unit.unit.functions.iter().flat_map(|f| f.code.insns.iter()).filter(|w| w.check().is_err()).count(),
                Ok(Err(_)) => {}
            }
        }
        println!("{} files, {} panics, {bad} bad words", files.len(), panics.len());
        for p in panics.iter().take(30) {
            println!("  {}", p.display());
        }
        assert!(panics.is_empty() && bad == 0);
    }
}
