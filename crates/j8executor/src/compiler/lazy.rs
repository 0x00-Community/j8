//! Functions whose code is made when they are first called. A script is parsed and checked as a whole; of a function
//! that is put off, only where its text is and what the names around it are bound to is kept, and the text is parsed
//! again when the function is called.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ops::Range;

use j8bytecode::Unit;
use j8framework::{CodeKind, Error, ModuleInfo, Source};
use j8lockfree::OnceBox;
use oxc_allocator::Allocator;
use oxc_ast::ast::{Expression, Function as AstFunction, Statement};
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use rustc_hash::{FxHashMap, FxHashSet as HashSet};

use super::eval::EvalCaller;
use super::js::{Binding, Bound, Compiler, DebugInfo, Level, Place, Resolved};
use super::scope::{Decls, Resolver};

/// Functions with less text than this are compiled with the code around them: to parse them again costs more.
const WORTH_IT: u32 = 80;

/// Code, some of whose functions are put off.
#[derive(Clone)]
pub(crate) struct Program {
    pub unit: Unit,
    /// By their place in the unit.
    pub later: Vec<Arc<Deferred>>,
}

impl From<Unit> for Program {
    fn from(unit: Unit) -> Self {
        Self { unit, later: Vec::new() }
    }
}

impl Program {
    pub fn script(src: &Source<'_>, debug: DebugInfo) -> Result<Self, Error> {
        Compiler::compile_script(src, CodeKind::Script, None, false, debug, EvalCaller::default(), true)
    }

    pub fn module(src: &Source<'_>, debug: DebugInfo) -> Result<(Self, ModuleInfo), Error> {
        Compiler::compile_module(src, debug, true)
    }
}

/// A function that is put off.
pub(crate) struct Deferred {
    /// Its place in its unit.
    pub index: u32,
    pub params: u16,
    text: Range<u32>,
    self_name: bool,
    /// The code around it is.
    strict: bool,
    module: bool,
    hidden: bool,
    outside: Option<Arc<Outside>>,
    /// For the other isolates that run the script from a cache.
    made: OnceBox<Program>,
}

/// What the names of a scope are bound to, for the functions in it that are put off. Those in registers are not there:
/// no other function uses them.
pub(crate) struct Outside {
    parent: Option<Arc<Outside>>,
    names: FxHashMap<Box<str>, Known>,
    context: bool,
    dynamic: bool,
}

#[derive(Clone, Copy)]
struct Known {
    binding: Binding,
    constant: bool,
    /// It may be read before it is initialized.
    checked: bool,
    self_name: bool,
}

impl Outside {
    fn known(n: &Bound<'_>) -> Option<(Box<str>, Known)> {
        let known = Known { binding: n.binding, constant: n.constant, checked: n.ready.is_some(), self_name: n.self_name };
        (!matches!(n.binding, Binding::Reg(_))).then(|| (n.name.into(), known))
    }

    /// `level` and what is around it.
    fn of(level: &Level<'_>, parent: Option<Arc<Self>>) -> Arc<Self> {
        let mut names = FxHashMap::default();
        for (name, known) in level.names.iter().filter_map(Self::known) {
            names.entry(name).or_insert(known);
        }
        Arc::new(Self { parent, names, context: level.context.is_some(), dynamic: level.dynamic })
    }

    /// What `name` is, `depth` contexts further in; `None` for a global.
    pub fn resolve<'a>(&self, name: &'a str, mut depth: u32) -> Option<Resolved<'a>> {
        let mut at = Some(self);
        while let Some(o) = at {
            if let Some(n) = o.names.get(name).filter(|n| !(n.self_name && o.dynamic)) {
                let place = match n.binding {
                    Binding::Context(slot) => Place::Context { depth, slot },
                    Binding::Import(i) => Place::Import(i),
                    Binding::Reg(_) => unreachable!("a register of another function"),
                };
                return Some(Resolved { place, constant: n.constant, tdz: n.checked.then_some((0, true)) });
            }
            if o.dynamic {
                return Some(Resolved { place: Place::Lookup(name), constant: false, tdz: None });
            }
            depth += u32::from(o.context);
            at = o.parent.as_deref();
        }
        None
    }

    pub fn is_self_name(&self, name: &str) -> bool {
        let mut around = core::iter::successors(Some(self), |o| o.parent.as_deref());
        around.find_map(|o| o.names.get(name).map(|n| n.self_name && !o.dynamic)).unwrap_or(false)
    }
}

impl Drop for Outside {
    /// Scopes nest as deep as the text says, which the native stack need not bear.
    fn drop(&mut self) {
        let mut parent = self.parent.take();
        while let Some(mut o) = parent.and_then(Arc::into_inner) {
            parent = o.parent.take();
        }
    }
}

impl Compiler<'_, '_> {
    /// Puts `f` off when it can be and is worth it.
    pub(super) fn defer(&mut self, f: &AstFunction<'_>, self_name: bool) -> Option<Arc<Deferred>> {
        // What takes up most of the text is a wrapper around it, which is called at once
        let now = self.called_here.take() == Some(f.span.start) || f.span.size() as usize > self.src.text.len() / 2;
        // As the name of an expression, which it is parsed as later, these are errors
        let resumed = (f.generator || f.r#async) && f.id.as_ref().is_some_and(|id| matches!(id.name.as_str(), "await" | "yield"));
        // The code around an `eval` depends on more than names, and so does what uses the private names of a class
        if !self.lazy || now || resumed || f.span.size() < WORTH_IT || !self.eval_this.is_empty() || !self.classes.is_empty() {
            return None;
        }
        let index = u32::try_from(self.unit.len()).ok()?;
        let params = u16::try_from(f.params.items.len()).ok()?;
        let text = self.origin.wrapping_add(f.span.start)..self.origin.wrapping_add(f.span.end);
        let (strict, module, hidden, outside) = (self.strict_here(), self.module, self.hidden, self.outside());
        let d = Arc::new(Deferred { index, params, text, self_name, strict, module, hidden, outside, made: OnceBox::default() });
        self.later.push(Arc::clone(&d));
        Some(d)
    }

    fn outside(&mut self) -> Option<Arc<Outside>> {
        let known = self.levels.iter().rposition(|l| l.saved.is_some());
        let mut parent = known.map_or_else(|| self.around.clone(), |i| self.levels[i].saved.clone());
        for l in &mut self.levels[known.map_or(0, |i| i + 1)..] {
            l.saved = Some(Outside::of(l, parent));
            parent = l.saved.clone();
        }
        parent
    }
}

impl Deferred {
    /// The code of the function, which comes first, and of those in it. `script` is the text it is part of.
    pub fn compile(self: &Arc<Self>, script: &str, file: &str, name: &str) -> Result<Program, Error> {
        if let Some(made) = self.made.get() {
            return Ok(made.clone());
        }
        let text = script.get(self.text.start as usize..self.text.end as usize).expect("the text of a function");
        // Not a statement: it may have no name
        let made = self.parse(&Source { text: &alloc::format!("({text})"), file: &alloc::format!("{file}: function {name}") }, name)?;
        // Only a cache holds on to it besides who asks
        if Arc::strong_count(self) > 1 {
            self.made.get_or_init(|| made.clone());
        }
        Ok(made)
    }

    fn parse(&self, src: &Source<'_>, name: &str) -> Result<Program, Error> {
        Compiler::with_stack_for(src, || Compiler::short_or_long(src, |long| self.once(src, name, long)))
    }

    fn once(&self, src: &Source<'_>, name: &str, long: bool) -> Result<Option<Program>, Error> {
        let allocator = Allocator::default();
        let options = ParseOptions { parse_regular_expression: true, ..ParseOptions::default() };
        let kind = if self.module { SourceType::mjs() } else { SourceType::script() };
        let ret = Parser::new(&allocator, src.text, kind).with_options(options).parse();
        let mut e = match ret.program.body.first() {
            Some(Statement::ExpressionStatement(s)) => &s.expression,
            _ => return Err(src.unsupported(0, "a function that does not parse again")),
        };
        while let Expression::ParenthesizedExpression(p) = e {
            e = &p.expression;
        }
        let Expression::FunctionExpression(f) = e else { return Err(src.unsupported(0, "a function that does not parse again")) };
        let checked = SemanticBuilder::new().build(&ret.program);
        let mut r = Resolver::script(&[], Decls::TOP_THIS, &allocator, None, self.strict, HashSet::default(), None);
        r.function(f, self.self_name);
        r.written_once = Compiler::written_once(checked.semantic.scoping());
        let mut c = Compiler::new(src, &allocator, r, self.hidden, DebugInfo::Omit, long);
        // The text starts one early, for the parenthesis
        (c.lazy, c.module, c.origin) = (true, self.module, self.text.start.wrapping_sub(1));
        (c.around, c.around_strict) = (self.outside.clone(), self.strict);
        c.now(f, self.self_name, name)?;
        Ok((!c.overflow).then(|| c.compiled()))
    }
}
