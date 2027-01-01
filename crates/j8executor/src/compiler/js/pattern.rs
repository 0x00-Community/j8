//! Binding patterns, assignment targets and destructuring.

use j8bytecode::{Op, Runtime};
use j8framework::Error;
use oxc_ast::ast::{
    ArrayAssignmentTarget, ArrayPattern, AssignmentTarget, AssignmentTargetMaybeDefault, AssignmentTargetProperty, BindingPattern, Expression, MemberExpression, PropertyKey, SimpleAssignmentTarget,
};
use oxc_span::GetSpan;

use super::Compiler;
use crate::compiler::class_info::Private;
use crate::compiler::emit::{Label, Reg};
use crate::compiler::scope::{Hidden, THIS};

/// An evaluated assignment target: the object and key registers stay live until `target_release`.
pub(super) enum Target<'a> {
    Name(&'a str, u32),
    Named { obj: Reg, name: &'a str },
    Keyed { obj: Reg, key: Reg },
    Private { obj: Reg, name: &'a str, dot: u32, field: u32 },
    SuperNamed { receiver: Reg, name: &'a str },
    SuperKeyed { receiver: Reg, key: Reg },
}

impl<'a> Compiler<'a, '_> {
    /// Binds the pattern to `value`; `init` initializes declarations rather than assigning.
    pub(super) fn bind_pattern(&mut self, p: &'a BindingPattern<'a>, value: Reg, init: bool) -> Result<(), Error> {
        match p {
            BindingPattern::BindingIdentifier(id) => self.store(id.name.as_str(), init, value),
            BindingPattern::AssignmentPattern(a) => {
                let name = match &a.left {
                    BindingPattern::BindingIdentifier(id) => Some(id.name.as_str()),
                    _ => None,
                };
                let t = self.with_default(value, &a.right, name)?;
                self.bind_pattern(&a.left, t, init)?;
                self.release(t);
            }
            BindingPattern::ObjectPattern(o) => {
                let n = u16::try_from(o.properties.len()).map_err(|_| self.unsupported(o.span, "too many properties"))?;
                if o.properties.first().is_none_or(|p| p.key.is_computed()) {
                    self.require_object(value, o.rest.as_ref().filter(|_| o.properties.is_empty()).map_or(o.span.start, |r| r.argument.span().start));
                }
                // With a rest element: the source and the keys taken, for CopyDataPropertiesWithExcludedProperties.
                let list = o.rest.as_ref().map(|_| {
                    let l = self.temps(n + 1);
                    self.mov(l, value);
                    l
                });
                for (i, b) in (0u16..).zip(&o.properties) {
                    let t = self.temp();
                    match (self.static_name(&b.key), list) {
                        (Some(name), None) => {
                            if i == 0 {
                                self.at_first(b.value.span().start, !matches!(b.value, BindingPattern::AssignmentPattern(_)));
                            }
                            self.get_named(t, value, name);
                        }
                        (_, l) => {
                            let k = l.map_or_else(|| self.temp(), |l| l.offset(i + 1));
                            self.property_key_into(&b.key, k)?;
                            if i == 0 {
                                self.at_first(b.value.span().start, !matches!(b.value, BindingPattern::AssignmentPattern(_)));
                            }
                            self.op(Op::GetKeyed, t, value, k);
                        }
                    }
                    self.bind_pattern(&b.value, t, init)?;
                    self.release(t);
                }
                if let (Some(r), Some(l)) = (&o.rest, list) {
                    self.runtime(Runtime::InlineCopyDataPropertiesWithExcludedPropertiesOnStack, l, n + 1);
                    self.bind_pattern(&r.argument, l, init)?;
                    self.release(l);
                }
            }
            BindingPattern::ArrayPattern(a) => self.bind_array(a, a.span.start, value, init)?,
        }
        Ok(())
    }

    /// Places the first property a pattern takes: what the pattern names after it is at `target`, `plain` when that is all there is.
    fn at_first(&mut self, target: u32, plain: bool) {
        if plain { self.e().at_pattern(target) } else { self.at(target) }
    }

    /// Binds the pattern of a declaration or parameter to `value`, whose iteration is placed at `from`.
    pub(super) fn bind_declared(&mut self, p: &'a BindingPattern<'a>, from: u32, value: Reg) -> Result<(), Error> {
        match p {
            BindingPattern::ArrayPattern(a) => self.bind_array(a, from, value, true),
            p => self.bind_pattern(p, value, true),
        }
    }

    fn bind_array(&mut self, a: &'a ArrayPattern<'a>, at: u32, value: Reg, init: bool) -> Result<(), Error> {
        let iter = self.iterate(value, at);
        self.close_iterator_on_abrupt(iter, |c| {
            let t = c.temp();
            for e in &a.elements {
                c.iterator_next(iter, t);
                if let Some(e) = e.as_binding_pattern() {
                    c.bind_pattern(e, t, init)?;
                }
            }
            match &a.rest {
                Some(r) => {
                    c.iterator_rest(iter, t);
                    c.bind_pattern(&r.argument, t, init)?;
                }
                None => c.iterator_close(iter),
            }
            c.release(t);
            Ok(())
        })?;
        self.release(iter);
        Ok(())
    }

    /// A new temporary holding `value`, or the default when `value` is `undefined`.
    pub(super) fn with_default(&mut self, value: Reg, default: &'a Expression<'a>, name: Option<&'a str>) -> Result<Reg, Error> {
        let t = self.temp();
        self.mov(t, value);
        let mut skip = Label::default();
        self.branch_if(Op::JumpIfNotUndefined, t, &mut skip);
        match name {
            Some(n) => self.expr_named(default, n, t)?,
            None => self.expr(default, t)?,
        }
        self.bind(&mut skip);
        Ok(t)
    }

    /// `{} = value` throws for `undefined` and `null`; `pattern` is where the pattern is.
    pub(super) fn require_object(&mut self, value: Reg, pattern: u32) {
        let mut ok = Label::default();
        self.branch_if(Op::JumpIfNotNullish, value, &mut ok);
        let t = self.temp();
        self.mov(t, value);
        self.e().at_pattern(pattern);
        self.runtime(Runtime::ThrowPatternAssignmentNonCoercible, t, 1);
        self.release(t);
        self.bind(&mut ok);
    }

    /// `k = ` the property key.
    pub(super) fn property_key_into(&mut self, key: &'a PropertyKey<'a>, k: Reg) -> Result<(), Error> {
        match self.static_key(key) {
            Some(c) => {
                let c = c?;
                self.load_const(k, c);
            }
            None => {
                self.expr(key.as_expression().ok_or_else(|| self.unsupported(key.span(), "property key"))?, k)?;
                self.op(Op::ToName, k, k, Reg(0));
            }
        }
        Ok(())
    }

    /// Evaluates the object and key of a target.
    pub(super) fn target(&mut self, t: &'a SimpleAssignmentTarget<'a>) -> Result<Target<'a>, Error> {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = t {
            return Ok(Target::Name(id.name.as_str(), id.span.start));
        }
        match t.as_member_expression() {
            Some(MemberExpression::StaticMemberExpression(m)) if !matches!(m.object, Expression::Super(_)) => {
                let obj = self.temp();
                self.expr(&m.object, obj)?;
                Ok(Target::Named { obj, name: m.property.name.as_str() })
            }
            Some(MemberExpression::ComputedMemberExpression(m)) if !matches!(m.object, Expression::Super(_)) => {
                let obj = self.temp();
                self.expr(&m.object, obj)?;
                let key = self.temp();
                self.expr(&m.expression, key)?;
                Ok(Target::Keyed { obj, key })
            }
            Some(MemberExpression::StaticMemberExpression(m)) => {
                let receiver = self.temp();
                self.load(THIS, receiver);
                Ok(Target::SuperNamed { receiver, name: m.property.name.as_str() })
            }
            Some(MemberExpression::ComputedMemberExpression(m)) => {
                let receiver = self.temp();
                self.load(THIS, receiver);
                let key = self.temp();
                self.expr(&m.expression, key)?;
                Ok(Target::SuperKeyed { receiver, key })
            }
            Some(MemberExpression::PrivateFieldExpression(p)) => {
                let obj = self.temp();
                self.expr(&p.object, obj)?;
                Ok(Target::Private { obj, name: Hidden::private(self.alloc, &p.field), dot: self.operator(p.object.span().end), field: p.field.span.start })
            }
            _ => Err(self.unsupported(t.span(), "assignment target")),
        }
    }

    /// `d = ` the target's current value, which is placed where the target was evaluated.
    pub(super) fn target_load(&mut self, t: &Target<'a>, d: Reg) {
        match *t {
            Target::Name(n, pos) => self.load_at(n, pos, d),
            Target::Named { obj, name } => self.get_named(d, obj, name),
            Target::Keyed { obj, key } => self.op(Op::GetKeyed, d, obj, key),
            Target::Private { obj, name, dot, .. } => {
                self.at(dot);
                self.private_get(obj, name, d);
            }
            Target::SuperNamed { receiver, name } => self.super_named_get(receiver, name, d),
            Target::SuperKeyed { receiver, key } => self.super_keyed_get(receiver, key, d),
        }
    }

    /// The target `= v`, by what is written at `at`.
    pub(super) fn target_store(&mut self, t: &Target<'a>, at: u32, v: Reg) {
        if !matches!(t, Target::Name(..)) {
            self.at(at);
        }
        match *t {
            Target::Name(n, pos) => self.store_at(n, false, pos, Some(at), v),
            Target::Named { obj, name } => self.set_named(v, obj, name),
            Target::Keyed { obj, key } => self.set_keyed(v, obj, key),
            Target::Private { obj, name, field, .. } => {
                if matches!(self.private_kind(name), Some(Private::Method { .. } | Private::Accessor { .. })) {
                    self.at(field);
                }
                self.private_set(obj, name, v);
            }
            Target::SuperNamed { receiver, name } => {
                let args = self.temps(5);
                self.mov(args, receiver);
                self.load_home(args.offset(1));
                self.string(args.offset(2), name);
                self.mov(args.offset(3), v);
                let strict = self.strict_here();
                self.boolean(args.offset(4), strict);
                self.runtime(Runtime::StoreToSuper, args, 5);
                self.release(args);
            }
            Target::SuperKeyed { receiver, key } => {
                let args = self.temps(5);
                self.mov(args, receiver);
                self.load_home(args.offset(1));
                self.mov(args.offset(2), key);
                self.mov(args.offset(3), v);
                let strict = self.strict_here();
                self.boolean(args.offset(4), strict);
                self.runtime(Runtime::StoreKeyedToSuper, args, 5);
                self.release(args);
            }
        }
    }

    pub(super) fn target_release(&mut self, t: &Target<'a>) {
        match *t {
            Target::Name(..) => {}
            Target::Named { obj, .. } | Target::Keyed { obj, .. } | Target::Private { obj, .. } => self.release(obj),
            Target::SuperNamed { receiver, .. } | Target::SuperKeyed { receiver, .. } => self.release(receiver),
        }
    }

    /// Destructuring assignment: the target `= value`.
    pub(super) fn assign_target(&mut self, t: &'a AssignmentTarget<'a>, value: Reg) -> Result<(), Error> {
        self.assign_target_at(t, t.span().start, value)
    }

    /// `assign_target`, where an array pattern takes its iterator at `at`.
    pub(super) fn assign_target_at(&mut self, t: &'a AssignmentTarget<'a>, at: u32, value: Reg) -> Result<(), Error> {
        match t {
            AssignmentTarget::ArrayAssignmentTarget(a) => self.assign_array(a, at, value)?,
            AssignmentTarget::ObjectAssignmentTarget(o) => {
                let computed = |p: &AssignmentTargetProperty<'_>| matches!(p, AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) if p.name.is_computed());
                if o.properties.first().is_none_or(computed) {
                    self.require_object(value, o.rest.as_ref().filter(|_| o.properties.is_empty()).map_or(o.span.start, |r| r.target.span().start));
                }
                let n = u16::try_from(o.properties.len()).map_err(|_| self.unsupported(o.span, "too many properties"))?;
                let list = o.rest.as_ref().map(|_| {
                    let l = self.temps(n + 1);
                    self.mov(l, value);
                    l
                });
                for (i, p) in (0u16..).zip(&o.properties) {
                    match p {
                        AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(id) => {
                            let name = id.binding.name.as_str();
                            if let Some(l) = list {
                                self.string(l.offset(i + 1), name);
                            }
                            let v = self.temp();
                            if i == 0 {
                                self.at_first(id.binding.span.start, id.init.is_none());
                            }
                            self.get_named(v, value, name);
                            let v2 = match &id.init {
                                Some(d) => self.with_default(v, d, Some(name))?,
                                None => v,
                            };
                            self.store_at(name, false, id.binding.span.start, Some(id.binding.span.start), v2);
                            self.release(v);
                        }
                        AssignmentTargetProperty::AssignmentTargetPropertyProperty(pp) => {
                            let k = list.map_or_else(|| self.temp(), |l| l.offset(i + 1));
                            self.property_key_into(&pp.name, k)?;
                            let v = self.temp();
                            if i == 0 {
                                let plain = pp.binding.as_assignment_target().is_some_and(|t| t.as_member_expression().is_none());
                                self.at_first(pp.binding.span().start, plain);
                            }
                            self.op(Op::GetKeyed, v, value, k);
                            self.assign_maybe_default(&pp.binding, v)?;
                            if list.is_none() {
                                self.release(k);
                            } else {
                                self.release(v);
                            }
                        }
                    }
                }
                if let (Some(r), Some(l)) = (&o.rest, list) {
                    self.runtime(Runtime::InlineCopyDataPropertiesWithExcludedPropertiesOnStack, l, n + 1);
                    self.assign_target(&r.target, l)?;
                    self.release(l);
                }
            }
            t => {
                let s = t.as_simple_assignment_target().ok_or_else(|| self.unsupported(t.span(), "assignment target"))?;
                let target = self.target(s)?;
                self.target_store(&target, s.span().start, value);
                self.target_release(&target);
            }
        }
        Ok(())
    }

    fn assign_array(&mut self, a: &'a ArrayAssignmentTarget<'a>, at: u32, value: Reg) -> Result<(), Error> {
        let iter = self.iterate(value, at);
        self.close_iterator_on_abrupt(iter, |c| {
            for e in &a.elements {
                let Some(e) = e.as_assignment_target_maybe_default() else {
                    let t = c.temp();
                    c.iterator_next(iter, t);
                    c.release(t);
                    continue;
                };
                let (binding, default, name) = match e {
                    AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => (&d.binding, Some(&d.init), Self::identifier_ref(d.span.start, &d.binding)),
                    t => (t.as_assignment_target().ok_or_else(|| c.unsupported(t.span(), "assignment target"))?, None, None),
                };
                let mark = c.mark();
                let pre = c.pre_target(binding)?;
                let v = c.temp();
                c.iterator_next(iter, v);
                let v2 = match default {
                    Some(d) => c.with_default(v, d, name)?,
                    None => v,
                };
                c.put_target(pre.as_ref(), binding, v2)?;
                c.release_to(mark);
            }
            match &a.rest {
                Some(r) => {
                    let mark = c.mark();
                    let pre = c.pre_target(&r.target)?;
                    let v = c.temp();
                    c.iterator_rest(iter, v);
                    c.put_target(pre.as_ref(), &r.target, v)?;
                    c.release_to(mark);
                }
                None => c.iterator_close(iter),
            }
            Ok(())
        })?;
        self.release(iter);
        Ok(())
    }

    /// A simple target is evaluated before the iterator steps; a nested pattern after.
    fn pre_target(&mut self, t: &'a AssignmentTarget<'a>) -> Result<Option<Target<'a>>, Error> {
        match t.as_simple_assignment_target() {
            Some(s) => Ok(Some(self.target(s)?)),
            None => Ok(None),
        }
    }

    fn put_target(&mut self, pre: Option<&Target<'a>>, t: &'a AssignmentTarget<'a>, v: Reg) -> Result<(), Error> {
        match pre {
            Some(target) => {
                self.target_store(target, t.span().start, v);
                Ok(())
            }
            None => self.assign_target(t, v),
        }
    }

    fn assign_maybe_default(&mut self, e: &'a AssignmentTargetMaybeDefault<'a>, value: Reg) -> Result<(), Error> {
        match e {
            AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(d) => {
                let v = self.with_default(value, &d.init, Self::identifier_ref(d.span.start, &d.binding))?;
                self.assign_target(&d.binding, v)?;
                self.release(v);
                Ok(())
            }
            t => self.assign_target(t.as_assignment_target().ok_or_else(|| self.unsupported(t.span(), "assignment target"))?, value),
        }
    }
}
