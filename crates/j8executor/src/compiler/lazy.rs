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
use oxc_ast::ast::{Expression, ObjectPropertyKind, Statement};
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::SemanticBuilder;
use oxc_span::{SourceType, Span};
use rustc_hash::{FxHashMap, FxHashSet as HashSet};

use super::class_info::ClassInfo;
use super::eval::EvalCaller;
use super::flavor::{Flavor, Kind};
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
    /// Of a method: from its parameters on.
    text: Range<u32>,
    flavor: Flavor,
    self_name: bool,
    module: bool,
    hidden: bool,
    around: Around,
    /// For the other isolates that run the script from a cache.
    made: OnceBox<Program>,
}

/// What a function that is put off needs to know of the code around it.
#[derive(Clone, Default)]
pub(crate) struct Around {
    pub scopes: Option<Arc<Outside>>,
    pub strict: bool,
    /// The name of its home object, of an arrow function that of the function around it.
    pub home: Option<&'static str>,
    /// Of an arrow function: what it is in.
    pub caller: EvalCaller,
}

impl Around {
    pub fn classes(&self) -> impl Iterator<Item = &ClassInfo> {
        Outside::outwards(self.scopes.as_deref()).filter_map(|o| o.class.as_deref())
    }
}

/// What the names of a scope are bound to, for the functions in it that are put off. Those in registers are not there:
/// no other function uses them.
pub(crate) struct Outside {
    parent: Option<Arc<Outside>>,
    names: FxHashMap<Box<str>, Known>,
    context: bool,
    dynamic: bool,
    class: Option<Arc<ClassInfo>>,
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
        Arc::new(Self { parent, names, context: level.context.is_some(), dynamic: level.dynamic, class: level.class.clone() })
    }

    fn outwards(from: Option<&Self>) -> impl Iterator<Item = &Self> {
        core::iter::successors(from, |o| o.parent.as_deref())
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
        Self::outwards(Some(self)).find_map(|o| o.names.get(name).map(|n| n.self_name && !o.dynamic)).unwrap_or(false)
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
    /// Puts the function at `span` off when it can be and is worth it.
    pub(super) fn defer(&mut self, name: &str, flavor: Flavor, span: Span, params: u16, self_name: bool, home: Option<&'static str>) -> Option<Arc<Deferred>> {
        // What takes up most of the text is a wrapper around it, which is called at once
        let now = self.called_here.take() == Some(span.start) || span.size() as usize > self.src.text.len() / 2;
        // As the name of an expression, which it is parsed as later, these are errors
        let resumed = flavor.kind == Kind::Normal && (flavor.generator || flavor.asynchronous) && matches!(name, "await" | "yield");
        // What these do depends on the class
        let of_class = matches!(flavor.kind, Kind::Constructor { .. } | Kind::Initializer { .. });
        // The code around an `eval` depends on more than names
        if !self.lazy || now || resumed || of_class || span.size() < WORTH_IT || !self.eval_this.is_empty() {
            return None;
        }
        let index = u32::try_from(self.unit.len()).ok()?;
        let text = self.origin.wrapping_add(span.start)..self.origin.wrapping_add(span.end);
        let around = Around { scopes: self.outside(), strict: self.strict_here(), home, caller: self.eval_caller() };
        let d = Arc::new(Deferred { index, params, text, flavor, self_name, module: self.module, hidden: self.hidden, around, made: OnceBox::default() });
        self.later.push(Arc::clone(&d));
        Some(d)
    }

    fn outside(&mut self) -> Option<Arc<Outside>> {
        let known = self.levels.iter().rposition(|l| l.saved.is_some());
        let mut parent = known.map_or_else(|| self.around.scopes.clone(), |i| self.levels[i].saved.clone());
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
        let made = self.parse(&Source { text: &alloc::format!("{}{text}{}", self.before(), if self.is_method() { "})" } else { ")" }), file: &alloc::format!("{file}: function {name}") }, name)?;
        // Only a cache holds on to it besides who asks
        if Arc::strong_count(self) > 1 {
            self.made.get_or_init(|| made.clone());
        }
        Ok(made)
    }

    fn is_method(&self) -> bool {
        matches!(self.flavor.kind, Kind::Method | Kind::Getter | Kind::Setter)
    }

    /// What makes an expression of the text: a function may have no name, the key of a method may be any code.
    fn before(&self) -> &'static str {
        match (self.is_method(), self.flavor.asynchronous, self.flavor.generator) {
            (false, ..) => "(",
            (true, false, false) => "({m",
            (true, false, true) => "({*m",
            (true, true, false) => "({async m",
            (true, true, true) => "({async*m",
        }
    }

    fn parse(&self, src: &Source<'_>, name: &str) -> Result<Program, Error> {
        Compiler::with_stack_for(src, || Compiler::short_or_long(src, |long| self.once(src, name, long)))
    }

    fn once(&self, src: &Source<'_>, name: &str, long: bool) -> Result<Option<Program>, Error> {
        let allocator = Allocator::default();
        let options = ParseOptions { parse_regular_expression: true, ..ParseOptions::default() };
        let kind = if self.module { SourceType::mjs() } else { SourceType::script() };
        let ret = Parser::new(&allocator, src.text, kind).with_options(options).parse();
        let again = || src.unsupported(0, "a function that does not parse again");
        let Some(Statement::ExpressionStatement(s)) = ret.program.body.first() else { return Err(again()) };
        let e = s.expression.without_parentheses();
        let method = match e {
            Expression::ObjectExpression(o) => match o.properties.first() {
                Some(ObjectPropertyKind::ObjectProperty(p)) => &p.value,
                _ => return Err(again()),
            },
            e => e,
        };
        let checked = SemanticBuilder::new().build(&ret.program);
        let mut r = Resolver::script(&[], Decls::TOP_THIS, &allocator, None, self.around.strict, HashSet::default(), None);
        match method {
            Expression::FunctionExpression(f) => r.function(f, self.self_name),
            Expression::ArrowFunctionExpression(a) => r.arrow(a),
            _ => return Err(again()),
        }
        r.written_once = Compiler::written_once(checked.semantic.scoping());
        let mut c = Compiler::new(src, &allocator, r, self.hidden, DebugInfo::Omit, long);
        let before = u32::try_from(self.before().len()).expect("a few bytes");
        (c.lazy, c.module, c.origin) = (true, self.module, self.text.start.wrapping_sub(before));
        (c.around, c.called_here) = (self.around.clone(), Some(before));
        match method {
            Expression::FunctionExpression(f) if self.is_method() => {
                c.next_home = self.around.home;
                c.method(name, f, self.flavor.kind)?
            }
            Expression::FunctionExpression(f) => c.plain_function(f, self.self_name, name)?,
            Expression::ArrowFunctionExpression(a) => c.arrow(a, name)?,
            _ => return Err(again()),
        };
        Ok((!c.overflow).then(|| c.compiled()))
    }
}
