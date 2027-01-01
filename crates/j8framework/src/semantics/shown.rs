//! What messages say of values and of what cannot be done with them, as V8 words it. None of this runs code of the program.

use alloc::format;
use alloc::string::String;

use super::errors::ErrorKind;
use super::numbers::{index_of_str, number_text};
use crate::{Error, JsObject, Key, ObjectKind, Property, Scope, ScopeLocal, Slot, Value, ValueKind};

/// A longer one is not written out, as in V8.
const MAX_BIGINT_BITS: u64 = 6400;

impl<'scope> Scope<'scope, '_> {
    /// A value as a message shows it.
    pub fn describe(&self, v: Value<'scope>) -> String {
        self.shown(v).unwrap_or_else(|| v.as_object().map_or_else(String::new, |o| format!("[object {}]", self.tag_shown(o))))
    }

    /// A value a built-in function was given, with its type: `number 1`, `object null`.
    pub fn describe_typed(&self, v: Value<'scope>) -> String {
        let kind = self.type_of(v);
        match v.kind() {
            ValueKind::String(s) => format!("{kind} \"{}\"", &**s),
            ValueKind::Null | ValueKind::Number(_) | ValueKind::Bool(_) => format!("{kind} {}", self.describe(v)),
            _ => String::from(kind),
        }
    }

    /// None for an object that has a text of its own but not one to be had without running code.
    fn shown(&self, v: Value<'scope>) -> Option<String> {
        Some(match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => String::from("undefined"),
            ValueKind::Null => String::from("null"),
            ValueKind::Bool(b) => String::from(if b { "true" } else { "false" }),
            ValueKind::Number(x) => String::from(&*number_text(x)),
            ValueKind::String(s) => String::from(&**s),
            ValueKind::Symbol(s) => String::from(&**self.symbol_descriptive(s)),
            ValueKind::BigInt(b) if b.0.bits() > MAX_BIGINT_BITS => String::from("<a very large BigInt>"),
            ValueKind::BigInt(b) => format!("{}", b.0),
            ValueKind::Object(o) => return self.object_shown(o),
        })
    }

    fn object_shown(&self, o: JsObject<'scope>) -> Option<String> {
        if o.is_callable() {
            return Some(self.function_shown(o));
        }
        let target = Self::behind_proxies(o)?;
        let own = |of: JsObject<'scope>| self.data_property(of, "toString").and_then(Value::as_object);
        let text = own(target)?;
        let same = |of: JsObject<'scope>| own(of).is_some_and(|f| ScopeLocal::ptr_eq(f, text));
        if matches!(target.borrow().kind, ObjectKind::Error(_)) || same(self.context.error_proto(ErrorKind::Error)) {
            return Some(self.error_shown(target));
        }
        if !same(self.context.object_proto) {
            return None;
        }
        let constructor = self.data_property(target, "constructor")?.as_object()?;
        let name = self.data_property(constructor, "name")?.as_string().filter(|n| !n.is_empty())?;
        Some(format!("#<{}>", &**name))
    }

    fn function_shown(&self, o: JsObject<'scope>) -> String {
        let invoke = self.invoke;
        if let Some(text) = o.closure().and_then(|c| invoke.source_text(self, &c)) {
            return text;
        }
        let name = self.data_property(o, "name").and_then(Value::as_string);
        format!("function {}() {{ [native code] }}", name.as_ref().map_or("", |n| n))
    }

    fn error_shown(&self, o: JsObject<'scope>) -> String {
        // An object in there is not looked into: it could be the error itself
        let text = |v: Value<'scope>| v.as_object().map_or_else(|| self.describe(v), |o| format!("[object {}]", self.tag_shown(o)));
        let part = |key| self.data_property(o, key).filter(|v| *v != Value::Undefined).map(text);
        let (name, message) = (part("name").unwrap_or_else(|| String::from("Error")), part("message").unwrap_or_default());
        match (name.is_empty(), message.is_empty()) {
            (true, _) => message,
            (_, true) => name,
            _ => format!("{name}: {message}"),
        }
    }

    fn tag_shown(&self, o: JsObject<'scope>) -> String {
        if let Some(tag) = self.data_property_of(o, Key::Sym(self.context.symbols.to_string_tag)).and_then(Value::as_string) {
            return String::from(&**tag);
        }
        String::from(match &o.borrow().kind {
            ObjectKind::Array => "Array",
            ObjectKind::Date(_) => "Date",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::TypedArray(kind, _) => kind.name(),
            ObjectKind::Primitive(v) => match v.kind() {
                ValueKind::Number(_) => "Number",
                ValueKind::String(_) => "String",
                ValueKind::Bool(_) => "Boolean",
                _ => "Object",
            },
            _ => "Object",
        })
    }

    /// The object at the end of a chain of proxies; none when one of them is revoked.
    fn behind_proxies(o: JsObject<'scope>) -> Option<JsObject<'scope>> {
        let mut cur = o;
        loop {
            let next = match cur.borrow().kind {
                ObjectKind::Proxy(p) => p.target?,
                _ => return Some(cur),
            };
            cur = next;
        }
    }

    fn data_property(&self, o: JsObject<'scope>, key: &str) -> Option<Value<'scope>> {
        self.data_property_of(o, Key::Str(key))
    }

    fn data_property_of(&self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Option<Value<'scope>> {
        self.property_seen(o, key)?.value()
    }

    /// The property a key finds from `o` on, none behind a proxy.
    fn property_seen(&self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Option<Property<'scope>> {
        let mut cur = Some(o);
        while let Some(o) = cur {
            if matches!(o.borrow().kind, ObjectKind::Proxy(_)) {
                return None;
            }
            if let Some(p) = o.own_slot(self.mc, key) {
                return Some(p);
            }
            cur = o.proto();
        }
        None
    }

    /// Reading a property of null or undefined. Where a pattern takes a value apart the message says so.
    #[cold]
    #[inline(never)]
    pub(crate) fn cannot_read(&self, target: Value<'scope>, key: Value<'scope>) -> Error {
        let what = self.describe(target);
        let invoke = self.invoke;
        let message = match (invoke.taken_apart(self, target), self.shown(key)) {
            (Some(message), _) => message,
            (None, Some(key)) => format!("Cannot read properties of {what} (reading '{key}')"),
            (None, None) => format!("Cannot read properties of {what}"),
        };
        self.throw(ErrorKind::Type, &message)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn cannot_set(&self, target: Value<'scope>, key: Value<'scope>) -> Error {
        let what = self.describe(target);
        let message = match self.shown(key) {
            Some(key) => format!("Cannot set properties of {what} (setting '{key}')"),
            None => format!("Cannot set properties of {what}"),
        };
        self.throw(ErrorKind::Type, &message)
    }

    /// Why strict code could not give a property a value.
    #[cold]
    #[inline(never)]
    pub(crate) fn set_failure(&self, target: Value<'scope>, key: Key<'_, 'scope>) -> Error {
        let name = self.key_text(key);
        let kind = self.type_of(target);
        let shown = self.describe(target);
        let found = match (target.kind(), key) {
            (ValueKind::Object(o), _) if self.is_behind_proxy(o, key) => return self.trap_refused("set", &name),
            (ValueKind::Object(o), Key::Str("length")) if matches!(o.borrow().kind, ObjectKind::Array) => Some(Property { writable: false, ..Property::data(target) }),
            (ValueKind::Object(o), _) => self.property_seen(o, key),
            (ValueKind::String(s), Key::Str(k)) if k == "length" || index_of_str(k).is_some_and(|i| s.code_unit(i as usize).is_some()) => Some(Property { writable: false, ..Property::data(target) }),
            _ => self.proto_of(target).and_then(|o| self.property_seen(o, key)),
        };
        let message = match found {
            Some(Property { slot: Slot::Accessor { .. }, .. }) => format!("Cannot set property {name} of {shown} which has only a getter"),
            Some(Property { writable: false, .. }) => format!("Cannot assign to read only property '{name}' of {kind} '{shown}'"),
            _ if target.as_object().is_none() => format!("Cannot create property '{name}' on {kind} '{shown}'"),
            _ if target.as_object().is_some_and(|o| o.non_extensible()) => format!("Cannot add property {name}, object is not extensible"),
            _ => format!("Cannot assign to read only property '{name}' of {kind} '{shown}'"),
        };
        self.throw(ErrorKind::Type, &message)
    }

    /// As [`Scope::set_failure`] for a key that has yet to be made a property's name, which it is without running code.
    #[cold]
    #[inline(never)]
    pub(crate) fn set_keyed_failure(&self, target: Value<'scope>, key: Value<'scope>) -> Error {
        match key.kind() {
            ValueKind::Symbol(s) => self.set_failure(target, Key::Sym(s)),
            _ => self.set_failure(target, Key::Str(&self.describe(key))),
        }
    }

    /// Whether a proxy is asked for the property before anything else has it.
    fn is_behind_proxy(&self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> bool {
        let mut cur = Some(o);
        while let Some(o) = cur {
            if matches!(o.borrow().kind, ObjectKind::Proxy(_)) {
                return true;
            }
            if o.own_slot(self.mc, key).is_some() {
                return false;
            }
            cur = o.proto();
        }
        false
    }

    /// Why an object could not be given another prototype.
    #[cold]
    #[inline(never)]
    pub fn prototype_failure(&self, o: JsObject<'scope>) -> Error {
        if matches!(o.borrow().kind, ObjectKind::Proxy(_)) {
            return self.trap_refused("setPrototypeOf", "undefined");
        }
        if ScopeLocal::ptr_eq(o, self.context.object_proto) {
            return self.throw(ErrorKind::Type, "Immutable prototype object 'Object.prototype' cannot have their prototype set");
        }
        if o.non_extensible() {
            return self.throw(ErrorKind::Type, &format!("{} is not extensible", self.describe(o.into())));
        }
        self.throw(ErrorKind::Type, "Cyclic __proto__ value")
    }

    #[cold]
    pub(crate) fn trap_refused(&self, trap: &str, name: &str) -> Error {
        self.throw(ErrorKind::Type, &format!("'{trap}' on proxy: trap returned falsish for property '{name}'"))
    }

    /// Why strict code could not delete a property.
    #[cold]
    #[inline(never)]
    pub fn delete_failure(&self, target: Value<'scope>, key: Value<'scope>) -> Error {
        let name = self.describe(key);
        if target.as_object().is_some_and(|o| matches!(o.borrow().kind, ObjectKind::Proxy(_))) {
            return self.trap_refused("deleteProperty", &name);
        }
        self.throw(ErrorKind::Type, &format!("Cannot delete property '{name}' of {}", self.describe(target)))
    }

    /// Why a property could not be defined.
    #[cold]
    #[inline(never)]
    pub(crate) fn define_failure(&self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Error {
        let name = self.key_text(key);
        if matches!(o.borrow().kind, ObjectKind::Proxy(_)) {
            return self.trap_refused("defineProperty", &name);
        }
        let there = o.own_slot(self.mc, key).is_some();
        let message = if there || !o.non_extensible() { format!("Cannot redefine property: {name}") } else { format!("Cannot define property {name}, object is not extensible") };
        self.throw(ErrorKind::Type, &message)
    }

    #[cold]
    pub fn not_iterable(&self, v: Value<'scope>) -> Error {
        self.throw(ErrorKind::Type, &format!("{} is not iterable (cannot read property Symbol(Symbol.iterator))", self.describe_typed(v)))
    }

    /// `Function.prototype.apply` and its like for a value that cannot be called.
    #[cold]
    pub fn not_applicable(&self, how: &str, v: Value<'scope>) -> Error {
        let kind = self.type_of(v);
        let kind = match kind {
            "undefined" | "null" => String::from(kind),
            "object" if v == Value::Null => String::from("null"),
            "object" => format!("an {kind}"),
            _ => format!("a {kind}"),
        };
        self.throw(ErrorKind::Type, &format!("Function.prototype.{how} was called on {}, which is {kind} and not a function", self.describe(v)))
    }

    #[cold]
    pub fn not_callable(&self, v: Value<'scope>) -> Error {
        self.throw(ErrorKind::Type, &format!("{} is not a function", self.describe_typed(v)))
    }
}
