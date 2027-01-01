use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{CodeKind, Error, JsObject, Native, ObjectKind, Property, Scope, Slot, Value};

use crate::{Args, Installer};

struct Functions;

impl Functions {
    fn dynamic<'scope>(
        a: &mut Scope<'scope, '_>,
        args: &[Value<'scope>],
        new_target: Value<'scope>,
        prefix: &str,
        fallback: fn(&j8framework::Context<'scope>) -> JsObject<'scope>,
    ) -> Result<Value<'scope>, Error> {
        let (params, body) = match args.split_last() {
            Some((&body, params)) => (params, body),
            None => (&[][..], Value::Undefined),
        };
        let mut hidden = false;
        let mut params_text = Vec::with_capacity(params.len());
        for &p in params {
            let s = a.to_string(p)?;
            hidden |= s.lone_surrogates();
            params_text.push(s.source_text());
        }
        let body = match body.kind() {
            ValueKind::Undefined => String::new(),
            b => {
                let s = a.to_string(Value::from(b))?;
                hidden |= s.lone_surrogates();
                s.source_text()
            }
        };
        let src = alloc::format!("({prefix} anonymous({}\n) {{\n{body}\n}})", params_text.join(","));
        let f = a.eval_text(&src, CodeKind::Eval, hidden)?;
        if let Some(fo) = f.as_object()
            && new_target != Value::Undefined
        {
            let proto = a.proto_from_ctor(new_target, fallback)?;
            fo.set_proto(a.mc, Some(proto));
        }
        Ok(f)
    }

    fn function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "function", |c| c.function_proto)
    }

    fn generator_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "function*", |c| c.generator_function_proto)
    }

    fn async_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "async function", |c| c.async_function_proto)
    }

    fn async_generator_function<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::dynamic(a, args, a.new_target, "async function*", |c| c.async_generator_function_proto)
    }

    fn eval<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        match args.at(0).kind() {
            ValueKind::String(s) => {
                let src = s.source_text();
                let hidden = s.lone_surrogates();
                a.gc_safe.set(true);
                a.eval_text(&src, CodeKind::Eval, hidden)
            }
            v => Ok(Value::from(v)),
        }
    }
}

impl<'scope> Installer<'_, 'scope> {
    fn restricted(&self) {
        let r = self.context;
        let thrower = r.throw_type_error;
        self.fixed(thrower, "length", 0.0.into());
        self.fixed(thrower, "name", self.text(""));
        thrower.get().set_non_extensible(true);
        for name in ["arguments", "caller"] {
            let slot = Slot::Accessor { get: Some(thrower), set: Some(thrower) };
            r.function_proto.define(self.mc, name, Property { slot, enumerable: false, writable: false, configurable: true });
        }
    }

    pub(crate) fn functions(&mut self) {
        let r = self.context;
        let ctor = self.constructor("Function", Functions::function, r.function_proto, 1);
        let kinds: [(&str, j8framework::NativeFn, j8framework::JsObject<'scope>, Option<j8framework::JsObject<'scope>>); 3] = [
            ("GeneratorFunction", Functions::generator_function, r.generator_function_proto, Some(r.generator_proto)),
            ("AsyncFunction", Functions::async_function, r.async_function_proto, None),
            ("AsyncGeneratorFunction", Functions::async_generator_function, r.async_generator_function_proto, Some(r.async_generator_proto)),
        ];
        for (name, f, proto, instances) in kinds {
            let c = r.named_native(self.mc, f, name, 1);
            if let ObjectKind::Native(n) = &mut c.borrow_mut(self.mc).kind {
                n.constructor = true;
            }
            c.define(self.mc, "prototype", Property::fixed(proto.into()));
            c.set_proto(self.mc, Some(ctor));
            proto.define(self.mc, "constructor", Property { writable: false, ..Property::hidden(c.into()) });
            if let Some(i) = instances {
                proto.define(self.mc, "prototype", Property { writable: false, ..Property::hidden(i.into()) });
                i.define(self.mc, "constructor", Property { writable: false, ..Property::hidden(proto.into()) });
            }
        }
        r.eval.borrow_mut(self.mc).kind = ObjectKind::Native(Native::function(Functions::eval).of_realm(r.realm));
        r.name_function(self.mc, r.eval, "eval", Some(1));
        r.global.define(self.mc, "eval", Property::hidden(r.eval.into()));
        self.restricted();
    }
}
