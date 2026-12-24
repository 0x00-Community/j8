//! `ShadowRealm` (the TC39 proposal): code run in a realm of its own that shares no object with this one. Only primitives cross, and functions, each as a
//! wrapper made for the other side.

use alloc::{vec, vec::Vec};

use j8framework::{Capability, Context, Error, ErrorKind, JsObject, Key, ObjectData, ObjectKind, Property, Reaction, Scope, ScopeLocal, Value, ValueKind};

use crate::{Args, Builtins, Installer};

struct Shadows;

impl Shadows {
    fn construct<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if a.new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, "Constructor ShadowRealm requires 'new'"));
        }
        let proto = a.proto_from_ctor(a.new_target, |c| c.shadow_realm_proto)?;
        let realm = a.create_realm(&Builtins);
        a.forget_realm(realm.realm);
        Ok(ObjectData { kind: ObjectKind::ShadowRealm(realm), proto: Some(proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn realm<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<ScopeLocal<'scope, Context<'scope>>, Error> {
        if let Some(o) = this.as_object()
            && let ObjectKind::ShadowRealm(realm) = &o.borrow().kind
        {
            return Ok(*realm);
        }
        Err(a.throw(ErrorKind::Type, "this is not a ShadowRealm"))
    }

    /// The slots of a function of the running realm for `v` of `theirs`: they hold both realms, which a number of a native does not.
    fn slots<'scope>(a: &Scope<'scope, '_>, v: Value<'scope>, theirs: ScopeLocal<'scope, Context<'scope>>, ours: ScopeLocal<'scope, Context<'scope>>) -> Vec<Value<'scope>> {
        let hold = |realm| ObjectData { kind: ObjectKind::ShadowRealm(realm), ..ObjectData::default() }.alloc(a.mc).into();
        vec![v, hold(theirs), hold(ours)]
    }

    fn slot(f: JsObject<'_>, i: usize) -> Value<'_> {
        match &f.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots[i],
            _ => unreachable!("a function made with slots"),
        }
    }

    /// What was thrown on the other side stays there: a `TypeError` of the running realm for it.
    fn crossed(a: &mut Scope<'_, '_>, e: Error) -> Error {
        match a.raise(e) {
            Error::Exception => {
                a.take_exception();
                a.throw(ErrorKind::Type, "The code in the other realm threw")
            }
            e => e,
        }
    }

    /// `GetWrappedValue`: `v` as `to` may have it.
    fn wrapped<'scope>(a: &mut Scope<'scope, '_>, to: ScopeLocal<'scope, Context<'scope>>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let Some(target) = v.as_object() else { return Ok(v) };
        if !a.is_callable(v) {
            return Err(a.throw(ErrorKind::Type, "An object that is not callable cannot go to another realm"));
        }
        let realm = a.function_realm(target)?;
        let slots = Self::slots(a, v, a.realm_or_running(realm), to);
        let f = to.native_closure(a.mc, Self::call, slots, false);
        let (length, name) = Self::length_and_name(a, target).map_err(|e| Self::crossed(a, e))?;
        for (key, v) in [("length", length), ("name", name)] {
            f.define(a.mc, key, Property { writable: false, ..Property::hidden(v) });
        }
        Ok(f.into())
    }

    /// `CopyNameAndLength`
    fn length_and_name<'scope>(a: &mut Scope<'scope, '_>, target: JsObject<'scope>) -> Result<(Value<'scope>, Value<'scope>), Error> {
        let mut length = 0.0;
        if a.get_own_property(target, Key::Str("length"))?.is_some()
            && let ValueKind::Number(n) = a.get_named(target.into(), "length")?.kind()
            && n > 0.0
        {
            length = libm::trunc(n);
        }
        let name = a.get_named(target.into(), "name")?;
        Ok((length.into(), if matches!(name.kind(), ValueKind::String(_)) { name } else { a.string("").into() }))
    }

    /// Calls the function that `f` wraps. It may be collected in: nothing from before the call is used after it.
    fn call<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let target = Self::slot(f, 0);
        if let Some(o) = target.as_object() {
            // One revoked since
            a.function_realm(o)?;
        }
        let theirs = Self::realm(a, Self::slot(f, 1))?;
        let passed = args.iter().map(|&v| Self::wrapped(a, theirs, v)).collect::<Result<Vec<_>, _>>()?;
        let this = Self::wrapped(a, theirs, this)?;
        let (r, _) = a.holding(&mut [], |a| a.call(target, this, &passed));
        let v = r.map_err(|e| Self::crossed(a, e))?;
        Self::wrapped(a, a.context, v)
    }

    fn evaluate<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let realm = Self::realm(a, this)?;
        let ValueKind::String(s) = args.at(0).kind() else {
            return Err(a.throw(ErrorKind::Type, "ShadowRealm.prototype.evaluate takes a string"));
        };
        let (src, hidden) = (s.source_text(), s.lone_surrogates());
        let (r, _) = a.holding(&mut [], |a| a.eval_in(realm, &src, hidden));
        let v = r?.map_err(|e| Self::crossed(a, e))?;
        Self::wrapped(a, a.context, v)
    }

    fn import_value<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let realm = Self::realm(a, this)?;
        let specifier = a.to_string(args.at(0))?;
        let name = args.at(1);
        if !matches!(name.kind(), ValueKind::String(_)) {
            return Err(a.throw(ErrorKind::Type, "The export name of ShadowRealm.prototype.importValue must be a string"));
        }
        let imported = a.enter_realm(realm, |a| a.import(specifier.into()))?;
        let on_fulfilled = a.context.native_closure(a.mc, Self::exported, Self::slots(a, name, realm, a.context), false);
        let on_rejected = a.context.native_closure(a.mc, Self::refused, Vec::new(), false);
        let promise = a.new_promise();
        let (resolve, reject) = a.promise_resolvers(promise);
        let capability = Capability { promise: promise.into(), resolve: resolve.into(), reject: reject.into() };
        a.perform_then(imported, Reaction::Then { on_fulfilled: on_fulfilled.into(), on_rejected: on_rejected.into(), capability: Some(capability) });
        Ok(promise.into())
    }

    /// `ExportGetter`
    fn exported<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (Some(exports), ValueKind::String(name)) = (args.at(0).as_object(), Self::slot(f, 0).kind()) else { unreachable!("a namespace and a name") };
        if a.get_own_property(exports, Key::Str(name.name()))?.is_none() {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("The module does not export '{}'", &**name)));
        }
        let v = a.get_named(exports.into(), name.name())?;
        Self::wrapped(a, a.context, v)
    }

    fn refused<'scope>(a: &mut Scope<'scope, '_>, _: JsObject<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Err(a.throw(ErrorKind::Type, "The module could not be imported in the other realm"))
    }
}

impl Installer<'_, '_> {
    pub(crate) fn shadow_realm(&self) {
        let proto = self.context.shadow_realm_proto;
        self.constructor("ShadowRealm", Shadows::construct, proto, 0);
        self.method(proto, "evaluate", Shadows::evaluate, 1);
        self.method(proto, "importValue", Shadows::import_value, 2);
    }
}
