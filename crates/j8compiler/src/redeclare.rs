//! Names declared twice where the language does not allow it.
//!
//! `oxc_semantic` looks for them too, but gives a function of a sloppy block to the function around it, and a `var` in a `catch` to what it caught.
//! So it refuses programs that are right, `function f() {} { var f }`, and takes some that are not, `let e; try {} catch (e) { var e }`.

use j8framework::Error;
use oxc_ast::ast::{
    ArrowFunctionExpression, BindingIdentifier, BindingPattern, BlockStatement, CatchClause, Class, ClassType, ForInStatement, ForOfStatement, ForStatement, FormalParameters, Function, FunctionType,
    IfStatement, ImportDeclaration, ImportDeclarationSpecifier, ObjectProperty, Program, PropertyKind, Statement, StaticBlock, SwitchStatement, VariableDeclaration, VariableDeclarationKind,
};
use oxc_ast_visit::{Visit, walk};
use oxc_semantic::SemanticBuilderReturn;
use oxc_syntax::{scope::ScopeFlags, symbol::SymbolFlags};
use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Default)]
struct Scope<'a> {
    /// The body of a function or a script: where a `var` ends up, and where a function is as one
    body: bool,
    /// `true` for a function that a sloppy block may declare again
    lexical: FxHashMap<&'a str, bool>,
    /// The `var`s declared in it or on their way through, and the parameters
    vars: FxHashSet<&'a str>,
    /// What the `catch` it belongs to caught. A `var` may have the name of a parameter that is no pattern.
    caught: FxHashSet<&'a str>,
    pattern: bool,
}

pub(crate) struct Redeclarations<'a> {
    scopes: Vec<Scope<'a>>,
    strict: bool,
    module: bool,
    method: bool,
    found: Option<&'a str>,
}

impl<'a> Redeclarations<'a> {
    /// Whether `message` of `oxc_semantic` is about this. Private names and `__proto__` of an object literal have the same words.
    pub fn is_about(message: &str) -> bool {
        message.strip_prefix("Identifier `").is_some_and(|m| m.ends_with("` has already been declared") && !m.starts_with('#') && !m.starts_with("__proto__`"))
    }

    pub fn check(file: &str, program: &Program<'a>, checked: &SemanticBuilderReturn<'_>) -> Result<(), Error> {
        // It is wrong only about names that it saw twice
        let scoping = checked.semantic.scoping();
        let twice = |id| !scoping.symbol_redeclarations(id).is_empty() && scoping.symbol_flags(id).intersects(SymbolFlags::Function | SymbolFlags::CatchVariable);
        if !checked.diagnostics.errors().any(|d| Self::is_about(&d.message)) && !scoping.symbol_ids().any(twice) {
            return Ok(());
        }
        let module = program.source_type.is_module();
        let mut r = Self { scopes: Vec::new(), strict: module || program.has_use_strict_directive(), module, method: false, found: None };
        r.within(Scope { body: true, ..Scope::default() }, |r| walk::walk_program(r, program));
        match r.found {
            Some(name) => Err(Error::Syntax(format!("{file}: Identifier `{name}` has already been declared"))),
            None => Ok(()),
        }
    }

    fn refuse(&mut self, name: &'a str, conflict: bool) {
        if conflict {
            self.found.get_or_insert(name);
        }
    }

    fn within(&mut self, scope: Scope<'a>, f: impl FnOnce(&mut Self)) {
        self.scopes.push(scope);
        f(self);
        self.scopes.pop();
    }

    fn block(&mut self, f: impl FnOnce(&mut Self)) {
        self.within(Scope::default(), f);
    }

    fn names<'p>(p: &'p BindingPattern<'a>) -> impl Iterator<Item = &'a str> + use<'p, 'a> {
        p.get_binding_identifiers().into_iter().map(|id| id.name.as_str())
    }

    fn lexical(&mut self, id: &BindingIdentifier<'a>, again: bool) {
        self.lexical_name(id.name.as_str(), again);
    }

    fn lexical_name(&mut self, name: &'a str, again: bool) {
        let s = self.scopes.last_mut().expect("a scope around every declaration");
        let taken = s.lexical.insert(name, again).is_some_and(|before| !(before && again));
        let conflict = taken || s.vars.contains(name) || s.caught.contains(name);
        self.refuse(name, conflict);
    }

    fn var(&mut self, name: &'a str) {
        let mut conflict = false;
        for s in self.scopes.iter_mut().rev() {
            conflict |= s.lexical.contains_key(name) || (s.pattern && s.caught.contains(name));
            s.vars.insert(name);
            if s.body {
                break;
            }
        }
        self.refuse(name, conflict);
    }

    /// The code of a function: `unique` when its parameters may not have the same name.
    fn code(&mut self, params: &FormalParameters<'a>, use_strict: bool, unique: bool, f: impl FnOnce(&mut Self)) {
        let saved = self.strict;
        self.strict |= use_strict;
        let simple = params.rest.is_none() && params.items.iter().all(|p| p.initializer.is_none() && matches!(p.pattern, BindingPattern::BindingIdentifier(_)));
        let mut scope = Scope { body: true, ..Scope::default() };
        for name in params.items.iter().map(|p| &p.pattern).chain(params.rest.iter().map(|r| &r.rest.argument)).flat_map(Self::names) {
            let conflict = !scope.vars.insert(name) && (unique || self.strict || !simple);
            self.refuse(name, conflict);
        }
        self.within(scope, f);
        self.strict = saved;
    }
}

impl<'a> Visit<'a> for Redeclarations<'a> {
    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let method = core::mem::take(&mut self.method);
        if it.r#type == FunctionType::FunctionDeclaration
            && let Some(id) = &it.id
        {
            if self.scopes.last().is_some_and(|s| s.body) && !(self.module && self.scopes.len() == 1) {
                self.var(id.name.as_str());
            } else {
                self.lexical(id, !self.strict && !it.r#async && !it.generator);
            }
        }
        self.code(&it.params, it.has_use_strict_directive(), method, |r| walk::walk_function(r, it, flags));
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.code(&it.params, it.has_use_strict_directive(), true, |r| walk::walk_arrow_function_expression(r, it));
    }

    fn visit_object_property(&mut self, it: &ObjectProperty<'a>) {
        self.visit_property_key(&it.key);
        self.method = it.method || it.kind != PropertyKind::Init;
        self.visit_expression(&it.value);
        self.method = false;
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if it.r#type == ClassType::ClassDeclaration
            && let Some(id) = &it.id
        {
            self.lexical(id, false);
        }
        let saved = core::mem::replace(&mut self.strict, true);
        walk::walk_class(self, it);
        self.strict = saved;
    }

    fn visit_static_block(&mut self, it: &StaticBlock<'a>) {
        self.within(Scope { body: true, ..Scope::default() }, |r| walk::walk_static_block(r, it));
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.block(|r| walk::walk_block_statement(r, it));
    }

    fn visit_switch_statement(&mut self, it: &SwitchStatement<'a>) {
        self.block(|r| walk::walk_switch_statement(r, it));
    }

    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        self.block(|r| walk::walk_for_statement(r, it));
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.block(|r| walk::walk_for_in_statement(r, it));
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.block(|r| walk::walk_for_of_statement(r, it));
    }

    /// A function that is a clause is as in a block of its own.
    fn visit_if_statement(&mut self, it: &IfStatement<'a>) {
        self.visit_expression(&it.test);
        let clause = |r: &mut Self, s: &Statement<'a>| r.block(|r| r.visit_statement(s));
        clause(self, &it.consequent);
        if let Some(s) = &it.alternate {
            clause(self, s);
        }
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        let mut scope = Scope::default();
        if let Some(p) = &it.param {
            scope.pattern = !matches!(p.pattern, BindingPattern::BindingIdentifier(_));
            for name in Self::names(&p.pattern) {
                let conflict = !scope.caught.insert(name);
                self.refuse(name, conflict);
            }
            self.visit_binding_pattern(&p.pattern);
        }
        self.within(scope, |r| walk::walk_block_statement(r, &it.body));
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        for name in it.declarations.iter().flat_map(|d| Self::names(&d.id)) {
            if it.kind == VariableDeclarationKind::Var { self.var(name) } else { self.lexical_name(name, false) }
        }
        walk::walk_variable_declaration(self, it);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        for s in it.specifiers.iter().flatten() {
            let id = match s {
                ImportDeclarationSpecifier::ImportSpecifier(s) => &s.local,
                ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => &s.local,
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => &s.local,
            };
            self.lexical(id, false);
        }
    }
}
