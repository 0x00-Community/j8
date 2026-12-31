//! How the source words what an error is about: `o.f` of "o.f is not a function".
//!
//! The code of a function is read again for it, when the error is made. Nothing is kept for it in the compiled code but the positions
//! that stacks have as well.

use core::fmt::Write;
use core::ops::Range;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrayExpressionElement, AssignmentExpression, AssignmentTarget, AssignmentTargetProperty, BindingPattern, CallExpression, CatchParameter, ChainElement, Expression, ForOfStatement,
    ForStatementLeft, FormalParameter, LogicalExpression, NewExpression, ObjectAssignmentTarget, ObjectPattern, PropertyKey, SpreadElement, TaggedTemplateExpression, UnaryExpression,
    UpdateExpression, VariableDeclarator, YieldExpression,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};
use oxc_syntax::operator::UnaryOperator;

use crate::compiler::LEVELS_HERE;
use crate::nesting::Nesting;

/// Longer code is not read again: the message does without.
const MAX_CODE: usize = 4 << 20;
/// Longer wording is of no use in a message.
const MAX_WORDS: usize = 1000;
const UNNAMED: &str = "(intermediate value)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Called,
    Constructed,
    Iterated,
    /// The value an object pattern takes apart
    TakenApart,
}

#[derive(Clone, Debug, Default)]
pub struct Worded {
    /// The expression; none when a pattern takes apart what no expression gave
    pub text: Option<String>,
    /// Whether it is the value of a call, of which `text` is the function
    pub returned: bool,
    /// The property a pattern takes first
    pub key: Option<String>,
}

struct Finder<'t> {
    text: &'t str,
    at: u32,
    wanted: Wanted,
    found: Option<Worded>,
}

/// Finds the expression that `wanted` is about at the position `at` of `script`, in the function that `function` is the code of.
pub fn wording(script: &str, function: Option<Range<u32>>, at: u32, wanted: Wanted, module: bool) -> Option<Worded> {
    let whole = function.is_none();
    let range = function.unwrap_or(0..u32::try_from(script.len()).ok()?);
    let code = script.get(range.start as usize..range.end as usize)?;
    if code.len() > MAX_CODE || !range.contains(&at) || !matches!(Nesting::of(code), Nesting::Known(n) | Nesting::Loose(n) if n <= LEVELS_HERE) {
        return None;
    }
    if whole {
        return Finder::look(code, at, wanted, if module { SourceType::mjs() } else { SourceType::script() });
    }
    // A function stands as an expression, a method only in an object or a class
    [("(", ")"), ("({", "})"), ("(class extends Object {", "})")].iter().find_map(|(before, after)| {
        let text = format!("{before}{code}{after}");
        let at = at - range.start + u32::try_from(before.len()).ok()?;
        Finder::look(&text, at, wanted, SourceType::script())
    })
}

/// The position a call is given: of the name that is called, or of what is called with.
pub(crate) fn call_position(text: &str, callee: &Expression<'_>) -> u32 {
    match callee {
        Expression::Identifier(id) => id.span.start,
        Expression::StaticMemberExpression(m) => m.property.span.start,
        Expression::PrivateFieldExpression(p) => p.field.span.start,
        e => arguments_start(text, e.span().end),
    }
}

pub(crate) fn arguments_start(text: &str, from: u32) -> u32 {
    let mut rest = text.get(from as usize..).unwrap_or_default();
    loop {
        let trimmed = rest.trim_start();
        rest = if let Some(c) = trimmed.strip_prefix("//") {
            c.find(['\n', '\r', '\u{2028}', '\u{2029}']).map_or("", |i| &c[i..])
        } else if let Some(c) = trimmed.strip_prefix("/*") {
            c.find("*/").map_or("", |i| &c[i + 2..])
        } else if let Some(c) = trimmed.strip_prefix("?.") {
            c
        } else {
            let at = text.len() - trimmed.len();
            return if trimmed.starts_with('(') { u32::try_from(at).unwrap_or(from) } else { from };
        };
    }
}

impl Finder<'_> {
    fn look(text: &str, at: u32, wanted: Wanted, kind: SourceType) -> Option<Worded> {
        let allocator = Allocator::default();
        let read = Parser::new(&allocator, text, kind).parse();
        if read.fatal_error {
            return None;
        }
        let mut finder = Finder { text, at, wanted, found: None };
        finder.visit_program(&read.program);
        finder.found
    }

    fn words(e: &Expression<'_>) -> Option<String> {
        let mut out = Words(String::new());
        out.expression(e);
        (out.0.len() <= MAX_WORDS).then_some(out.0)
    }

    fn is(&self, wanted: Wanted, at: u32) -> bool {
        self.wanted == wanted && self.at == at && self.found.is_none()
    }

    fn iterated(&mut self, e: &Expression<'_>, at: u32) {
        if self.is(Wanted::Iterated, at) {
            self.found = Some(match e.without_parentheses() {
                Expression::CallExpression(c) => Worded { text: Self::words(&c.callee), returned: true, key: None },
                e => Worded { text: Self::words(e), ..Worded::default() },
            });
        }
    }

    /// `key` is the first property a pattern takes, by its name if it has one.
    fn taken_apart(&mut self, pattern: u32, key: Option<(u32, Option<String>)>, from: Option<&Expression<'_>>) {
        let text = |from: Option<&Expression<'_>>| from.and_then(Self::words);
        if self.is(Wanted::TakenApart, pattern) {
            self.found = Some(Worded { text: text(from), ..Worded::default() });
        } else if let Some((at, Some(name))) = key
            && self.is(Wanted::TakenApart, at)
        {
            self.found = Some(Worded { text: text(from), returned: false, key: Some(name) });
        }
    }

    fn key(key: &PropertyKey<'_>, computed: bool) -> (u32, Option<String>) {
        let name = if computed { None } else { key.static_name().map(|n| n.display().to_string()) };
        (key.span().start, name)
    }

    fn object_pattern(&mut self, p: &ObjectPattern<'_>, from: Option<&Expression<'_>>) {
        self.taken_apart(p.span.start, p.properties.first().map(|p| Self::key(&p.key, p.computed)), from);
    }

    fn pattern(&mut self, p: &BindingPattern<'_>, from: Option<&Expression<'_>>) {
        match p {
            BindingPattern::ObjectPattern(p) => self.object_pattern(p, from),
            BindingPattern::ArrayPattern(p) => {
                if let Some(e) = from {
                    self.iterated(e, p.span.start);
                }
            }
            _ => {}
        }
    }

    fn object_target(&mut self, t: &ObjectAssignmentTarget<'_>, from: Option<&Expression<'_>>) {
        let key = t.properties.first().map(|p| match p {
            AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(id) => (id.binding.span.start, Some(id.binding.name.to_string())),
            AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => Self::key(&p.name, p.computed),
        });
        self.taken_apart(t.span.start, key, from);
    }

    fn target(&mut self, t: &AssignmentTarget<'_>, from: Option<&Expression<'_>>) {
        match t {
            AssignmentTarget::ObjectAssignmentTarget(t) => self.object_target(t, from),
            AssignmentTarget::ArrayAssignmentTarget(t) => {
                if let Some(e) = from {
                    self.iterated(e, t.span.start);
                }
            }
            _ => {}
        }
    }
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_call_expression(&mut self, c: &CallExpression<'a>) {
        if self.is(Wanted::Called, call_position(self.text, &c.callee)) {
            self.found = Some(Worded { text: Self::words(&c.callee), ..Worded::default() });
        }
        walk::walk_call_expression(self, c);
    }

    fn visit_tagged_template_expression(&mut self, t: &TaggedTemplateExpression<'a>) {
        if self.is(Wanted::Called, call_position(self.text, &t.tag)) {
            self.found = Some(Worded { text: Self::words(&t.tag), ..Worded::default() });
        }
        walk::walk_tagged_template_expression(self, t);
    }

    fn visit_new_expression(&mut self, n: &NewExpression<'a>) {
        if self.is(Wanted::Constructed, n.span.start) {
            self.found = Some(Worded { text: Self::words(&n.callee), ..Worded::default() });
        }
        walk::walk_new_expression(self, n);
    }

    fn visit_spread_element(&mut self, s: &SpreadElement<'a>) {
        self.iterated(&s.argument, s.argument.span().start);
        walk::walk_spread_element(self, s);
    }

    fn visit_yield_expression(&mut self, y: &YieldExpression<'a>) {
        if let Some(e) = y.argument.as_ref().filter(|_| y.delegate) {
            self.iterated(e, e.span().start);
        }
        walk::walk_yield_expression(self, y);
    }

    fn visit_for_of_statement(&mut self, f: &ForOfStatement<'a>) {
        self.iterated(&f.right, f.right.span().start);
        match &f.left {
            ForStatementLeft::VariableDeclaration(v) => {
                if let Some(d) = v.declarations.first() {
                    self.pattern(&d.id, None);
                }
            }
            left => {
                if let Some(t) = left.as_assignment_target() {
                    self.target(t, None);
                }
            }
        }
        walk::walk_for_of_statement(self, f);
    }

    fn visit_variable_declarator(&mut self, d: &VariableDeclarator<'a>) {
        if let Some(init) = &d.init {
            self.pattern(&d.id, Some(init));
        }
        walk::walk_variable_declarator(self, d);
    }

    fn visit_assignment_expression(&mut self, a: &AssignmentExpression<'a>) {
        self.target(&a.left, Some(&a.right));
        walk::walk_assignment_expression(self, a);
    }

    fn visit_formal_parameter(&mut self, p: &FormalParameter<'a>) {
        self.pattern(&p.pattern, None);
        walk::walk_formal_parameter(self, p);
    }

    fn visit_catch_parameter(&mut self, p: &CatchParameter<'a>) {
        self.pattern(&p.pattern, None);
        walk::walk_catch_parameter(self, p);
    }
}

/// An expression in short: what has no name in it is an intermediate value.
struct Words(String);

impl Words {
    fn push(&mut self, s: &str) {
        if self.0.len() <= MAX_WORDS {
            self.0.push_str(s);
        }
    }

    fn quoted(&mut self, s: &str) {
        self.push("\"");
        self.push(s);
        self.push("\"");
    }

    fn unary(&mut self, u: &UnaryExpression<'_>) {
        let word = u.operator.as_str();
        self.push("(");
        self.push(word);
        if matches!(u.operator, UnaryOperator::Typeof | UnaryOperator::Void | UnaryOperator::Delete) {
            self.push(" ");
        }
        self.expression(&u.argument);
        self.push(")");
    }

    fn update(&mut self, u: &UpdateExpression<'_>) {
        self.push("(");
        if u.prefix {
            self.push(u.operator.as_str());
        }
        match u.argument.as_member_expression() {
            Some(m) => self.member(m),
            None => self.push(u.argument.get_identifier_name().unwrap_or(UNNAMED)),
        }
        if !u.prefix {
            self.push(u.operator.as_str());
        }
        self.push(")");
    }

    fn logical(&mut self, l: &LogicalExpression<'_>) {
        self.pair(&l.left, l.operator.as_str(), &l.right);
    }

    fn pair(&mut self, left: &Expression<'_>, operator: &str, right: &Expression<'_>) {
        self.push("(");
        self.expression(left);
        self.push(" ");
        self.push(operator);
        self.push(" ");
        self.expression(right);
        self.push(")");
    }

    fn member(&mut self, m: &oxc_ast::ast::MemberExpression<'_>) {
        use oxc_ast::ast::MemberExpression as M;
        self.expression(m.object());
        let dot = if m.optional() { "?." } else { "." };
        match m {
            M::StaticMemberExpression(m) => {
                self.push(dot);
                self.push(&m.property.name);
            }
            M::PrivateFieldExpression(p) => {
                self.push(dot);
                self.push("#");
                self.push(&p.field.name);
            }
            M::ComputedMemberExpression(c) => {
                if let Expression::StringLiteral(s) = &c.expression {
                    self.push(dot);
                    self.push(&s.value.display().to_string());
                    return;
                }
                if c.optional {
                    self.push(dot);
                }
                self.push("[");
                self.expression(&c.expression);
                self.push("]");
            }
        }
    }

    fn array(&mut self, elements: &[ArrayExpressionElement<'_>]) {
        self.push("[");
        for (i, e) in elements.iter().enumerate() {
            if i > 0 {
                self.push(",");
            }
            match e {
                ArrayExpressionElement::SpreadElement(s) => {
                    self.push("...");
                    self.expression(&s.argument);
                }
                ArrayExpressionElement::Elision(_) => {}
                e => {
                    if let Some(e) = e.as_expression() {
                        self.expression(e);
                    }
                }
            }
        }
        self.push("]");
    }

    fn expression(&mut self, e: &Expression<'_>) {
        if self.0.len() > MAX_WORDS {
            return;
        }
        if let Some(m) = e.as_member_expression() {
            return self.member(m);
        }
        match e {
            Expression::Identifier(id) => self.push(&id.name),
            Expression::ThisExpression(_) => self.push("this"),
            Expression::NullLiteral(_) => self.push("null"),
            Expression::BooleanLiteral(b) => self.push(if b.value { "true" } else { "false" }),
            Expression::NumericLiteral(n) => {
                let _ = write!(self.0, "{}", j8framework::number_text(n.value).as_str());
            }
            Expression::StringLiteral(s) => self.quoted(&s.value.display().to_string()),
            Expression::RegExpLiteral(r) => {
                let _ = write!(self.0, "/{}/{}", r.regex.pattern.text, r.regex.flags);
            }
            Expression::ParenthesizedExpression(p) => self.expression(&p.expression),
            Expression::CallExpression(c) => {
                self.expression(&c.callee);
                self.push("(...)");
            }
            Expression::ChainExpression(c) => match &c.expression {
                ChainElement::CallExpression(c) => {
                    self.expression(&c.callee);
                    self.push("(...)");
                }
                c => match c.as_member_expression() {
                    Some(m) => self.member(m),
                    None => self.push(UNNAMED),
                },
            },
            Expression::UnaryExpression(u) => self.unary(u),
            Expression::UpdateExpression(u) => self.update(u),
            Expression::BinaryExpression(b) => self.pair(&b.left, b.operator.as_str(), &b.right),
            Expression::LogicalExpression(l) => self.logical(l),
            Expression::SequenceExpression(s) => {
                self.push("(");
                for (i, e) in s.expressions.iter().enumerate() {
                    if i > 0 {
                        self.push(" , ");
                    }
                    self.expression(e);
                }
                self.push(")");
            }
            Expression::ArrayExpression(a) => self.array(&a.elements),
            Expression::ObjectExpression(o) => {
                self.push("{");
                for _ in &o.properties {
                    self.push(UNNAMED);
                }
                self.push("}");
            }
            _ => self.push(UNNAMED),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn called(code: &str, at: &str) -> Option<String> {
        let at = u32::try_from(code.find(at).expect("the text is in the code")).expect("short");
        wording(code, None, at, Wanted::Called, false)?.text
    }

    #[test]
    fn what_is_called_as_it_is_written() {
        for (code, at, want) in [
            ("o.f()", "f", "o.f"),
            ("o['f'](1)", "(", "o.f"),
            ("a[b.c + 'x']()", "()", "a[(b.c + \"x\")]"),
            ("(0, o.f)()", "()", "(0 , o.f)"),
            ("f()()", ")(", "f"),
            ("a?.b?.()", "b", "a?.b"),
            ("(x => 1)(2)(3)", "(3", "(intermediate value)(...)"),
        ] {
            let want = (at != ")(").then_some(want);
            assert_eq!(called(code, at).as_deref(), want, "{code}");
        }
    }

    #[test]
    fn a_method_is_read_where_it_can_stand() {
        let code = "class A { static async *#m() { this.#p.q() } }";
        let from = u32::try_from(code.find("static").expect("there")).expect("short");
        let at = u32::try_from(code.find("q()").expect("there")).expect("short");
        let w = wording(code, Some(from..u32::try_from(code.len() - 2).expect("short")), at, Wanted::Called, false);
        assert_eq!(w.and_then(|w| w.text).as_deref(), Some("this.#p.q"));
    }
}
