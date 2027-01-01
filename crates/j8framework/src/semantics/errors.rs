//! Errors: making them, throwing them, and what they say.

use crate::{Error, JsObject, ObjectData, ObjectKind, Property, Scope, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    Error,
    Type,
    Reference,
    Range,
    Syntax,
    Eval,
    Uri,
    Aggregate,
    Suppressed,
}

impl ErrorKind {
    pub const ALL: [ErrorKind; 9] =
        [ErrorKind::Error, ErrorKind::Type, ErrorKind::Reference, ErrorKind::Range, ErrorKind::Syntax, ErrorKind::Eval, ErrorKind::Uri, ErrorKind::Aggregate, ErrorKind::Suppressed];

    pub fn name(self) -> &'static str {
        match self {
            ErrorKind::Error => "Error",
            ErrorKind::Type => "TypeError",
            ErrorKind::Reference => "ReferenceError",
            ErrorKind::Range => "RangeError",
            ErrorKind::Syntax => "SyntaxError",
            ErrorKind::Eval => "EvalError",
            ErrorKind::Uri => "URIError",
            ErrorKind::Aggregate => "AggregateError",
            ErrorKind::Suppressed => "SuppressedError",
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn error(&self, kind: ErrorKind, message: &str) -> JsObject<'scope> {
        let e = ObjectData { kind: ObjectKind::Error(self.capture()), proto: Some(self.context.error_proto(kind)), ..ObjectData::default() }.alloc(self.mc);
        let m = self.string(message);
        e.define(self.mc, "message", Property::hidden(m.into()));
        e
    }

    pub fn throw(&self, kind: ErrorKind, message: &str) -> Error {
        self.throw_value(self.error(kind, message).into())
    }

    pub fn module_not_found(&self, referrer: &str, specifier: &str) -> Error {
        let message = if referrer.is_empty() { alloc::format!("Cannot find module '{specifier}'") } else { alloc::format!("Cannot find module '{specifier}' imported from '{referrer}'") };
        self.throw(ErrorKind::Type, &message)
    }

    pub fn module_type_unknown(&self, specifier: &str, module_type: &str) -> Error {
        self.throw(ErrorKind::Type, &alloc::format!("Cannot import '{specifier}': '{module_type}' is not a module type this host loads"))
    }

    pub fn throw_value(&self, v: Value<'scope>) -> Error {
        self.mc.raise(v)
    }

    pub fn rethrow(&self, v: Value<'scope>) -> Error {
        self.mc.rethrow(v)
    }

    pub fn take_exception(&self) -> Value<'scope> {
        self.mc.take_exception().unwrap_or_default()
    }
}
