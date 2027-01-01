//! Type conversion (ECMA-262 7.1) and `typeof`.

use super::errors::ErrorKind;
use super::numbers::{MAX_SAFE_INTEGER, modulo_u32, number_text, parse_number};
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Error, JsObject, JsString, JsSymbol, Key, ObjectData, ObjectKind, Scope, Value};
use alloc::format;
use alloc::vec::Vec;
use num_traits::Zero;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hint {
    Default,
    Number,
    String,
}

/// What [`Scope::primed`] gives.
pub struct Primed<'a, 'scope> {
    pub this: Value<'scope>,
    pub args: alloc::borrow::Cow<'a, [Value<'scope>]>,
}

impl<'scope> Scope<'scope, '_> {
    pub fn is_callable(&self, v: Value<'scope>) -> bool {
        matches!(v.kind(), ValueKind::Object(o) if o.is_callable())
    }

    #[inline]
    pub fn to_boolean(&self, v: Value<'scope>) -> bool {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Null | ValueKind::Uninit => false,
            ValueKind::Bool(b) => b,
            ValueKind::Number(x) => !(x == 0.0 || x.is_nan()),
            ValueKind::String(s) => s.byte_len() != 0,
            ValueKind::BigInt(b) => !b.0.is_zero(),
            ValueKind::Symbol(_) | ValueKind::Object(_) => true,
        }
    }

    pub fn to_primitive(&mut self, v: Value<'scope>, hint: Hint) -> Result<Value<'scope>, Error> {
        if v.as_object().is_none() { Ok(v) } else { self.object_to_primitive(v, hint, false) }
    }

    /// [`Self::to_primitive`] for a caller that uses nothing it had once this returns: values may have moved.
    ///
    /// Everything else that converts has a `_safe` form of the same kind. What a primitive converts to runs no code, so those
    /// convert the objects here first, and leave the rest to the plain form.
    #[inline]
    pub fn to_primitive_safe(&mut self, v: Value<'scope>, hint: Hint) -> Result<Value<'scope>, Error> {
        if v.as_object().is_none() { Ok(v) } else { self.object_to_primitive(v, hint, true) }
    }

    fn object_to_primitive(&mut self, v: Value<'scope>, hint: Hint, safe: bool) -> Result<Value<'scope>, Error> {
        let mut held = [v];
        let key = Key::Sym(self.context.symbols.to_primitive);
        let exotic = self.keeping(&mut held, |a| a.get_key_in(v, key, v, safe))?;
        if !exotic.is_nullish() {
            let h = self.string(match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            });
            let r = self.call_in(exotic, held[0], &[h.into()], safe)?;
            if r.as_object().is_some() {
                return Err(self.throw(ErrorKind::Type, "Cannot convert object to primitive value"));
            }
            return Ok(r);
        }
        let order = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for name in order {
            let v = held[0];
            let f = self.keeping(&mut held, |a| a.get_key_in(v, Key::Str(name), v, safe))?;
            if self.is_callable(f) {
                let v = held[0];
                let r = self.keeping(&mut held, |a| a.call_in(f, v, &[], safe))?;
                if r.as_object().is_none() {
                    return Ok(r);
                }
            }
        }
        Err(self.throw(ErrorKind::Type, "Cannot convert object to primitive value"))
    }

    pub fn to_number(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        Ok(match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => f64::NAN,
            ValueKind::Null => 0.0,
            ValueKind::Bool(b) => f64::from(u8::from(b)),
            ValueKind::Number(x) => x,
            ValueKind::String(s) => parse_number(&s),
            ValueKind::Symbol(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a Symbol value to a number")),
            ValueKind::BigInt(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a BigInt value to a number")),
            ValueKind::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                return self.to_number(p);
            }
        })
    }

    /// See [`Self::to_primitive_safe`].
    pub fn to_number_safe(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let p = self.to_primitive_safe(v, Hint::Number)?;
        self.to_number(p)
    }

    pub fn to_int32(&mut self, v: Value<'scope>) -> Result<i32, Error> {
        Ok(modulo_u32(self.to_number(v)?).cast_signed())
    }

    pub fn to_uint32(&mut self, v: Value<'scope>) -> Result<u32, Error> {
        Ok(modulo_u32(self.to_number(v)?))
    }

    pub fn to_string(&mut self, v: Value<'scope>) -> Result<JsString<'scope>, Error> {
        Ok(match v.kind() {
            ValueKind::String(s) => s,
            ValueKind::Undefined | ValueKind::Uninit => self.string("undefined"),
            ValueKind::Null => self.string("null"),
            ValueKind::Bool(true) => self.string("true"),
            ValueKind::Bool(false) => self.string("false"),
            ValueKind::Number(x) => crate::JsStr::alloc_known(self.mc, &number_text(x), true),
            ValueKind::Symbol(_) => return Err(self.throw(ErrorKind::Type, "Cannot convert a Symbol value to a string")),
            ValueKind::BigInt(b) => self.string(&format!("{}", b.0)),
            ValueKind::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                return self.to_string(p);
            }
        })
    }

    /// See [`Self::to_primitive_safe`].
    pub fn to_string_safe(&mut self, v: Value<'scope>) -> Result<JsString<'scope>, Error> {
        let p = self.to_primitive_safe(v, Hint::String)?;
        self.to_string(p)
    }

    pub fn symbol_descriptive(&self, s: JsSymbol<'scope>) -> JsString<'scope> {
        self.name_string(&format!("Symbol({})", s.description.as_deref().unwrap_or("")))
    }

    pub fn type_of(&self, v: Value<'scope>) -> &'static str {
        match v.kind() {
            ValueKind::Undefined | ValueKind::Uninit => "undefined",
            ValueKind::Bool(_) => "boolean",
            ValueKind::Number(_) => "number",
            ValueKind::String(_) => "string",
            ValueKind::Symbol(_) => "symbol",
            ValueKind::BigInt(_) => "bigint",
            ValueKind::Object(o) if o.is_callable() => "function",
            ValueKind::Null | ValueKind::Object(_) => "object",
        }
    }

    pub fn to_object(&self, v: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match (v.kind(), self.proto_of(v)) {
            (ValueKind::Object(o), _) => Ok(o),
            (_, Some(proto)) => Ok(ObjectData { kind: ObjectKind::Primitive(v), proto: Some(proto), ..ObjectData::default() }.alloc(self.mc)),
            (_, None) => Err(self.throw(ErrorKind::Type, "Cannot convert undefined or null to object")),
        }
    }

    pub fn can_be_held_weakly(&self, v: Value<'scope>) -> bool {
        match v.kind() {
            ValueKind::Object(_) => true,
            ValueKind::Symbol(s) => !self.context.agent.symbol_registry.get().iter().any(|(_, x)| ScopeLocal::ptr_eq(*x, s)),
            _ => false,
        }
    }

    /// See [`Self::to_primitive_safe`].
    pub fn to_integer_or_infinity_safe(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let p = self.to_primitive_safe(v, Hint::Number)?;
        self.to_integer_or_infinity(p)
    }

    /// The receiver and the arguments of a native that begins by converting them in this order, each to what its hint says (without one it is left as it
    /// is): the objects among them are texts and numbers already, and what they ran could be collected in.
    ///
    /// For a native that has nothing yet. What cannot be converted ends it, and is left for the native to refuse: nothing after it may run.
    pub fn primed<'a>(&mut self, this: Value<'scope>, args: &'a [Value<'scope>], receiver: Option<Hint>, hints: &[Hint]) -> Result<Primed<'a, 'scope>, Error> {
        self.primed_in(this, args, receiver, hints.iter().copied())
    }

    /// As [`Self::primed`], for a native that converts all its arguments in the same way.
    pub fn primed_all<'a>(&mut self, this: Value<'scope>, args: &'a [Value<'scope>], receiver: Option<Hint>, hint: Hint) -> Result<Primed<'a, 'scope>, Error> {
        self.primed_in(this, args, receiver, core::iter::repeat(hint))
    }

    #[inline]
    fn primed_in<'a>(&mut self, this: Value<'scope>, args: &'a [Value<'scope>], receiver: Option<Hint>, hints: impl Iterator<Item = Hint> + Clone) -> Result<Primed<'a, 'scope>, Error> {
        let object = |v: &Value<'scope>| v.as_object().is_some();
        let any = (receiver.is_some() && object(&this)) || args.iter().zip(hints.clone()).any(|(v, _)| object(v));
        if !any {
            return Ok(Primed { this, args: alloc::borrow::Cow::Borrowed(args) });
        }
        let mut held: Vec<Value<'scope>> = core::iter::once(this).chain(args.iter().copied()).collect();
        for (i, hint) in core::iter::once(receiver).chain(hints.map(Some)).enumerate().take(held.len()) {
            let Some(hint) = hint else { continue };
            if i == 0 && held[0].is_nullish() {
                break;
            }
            let v = held[i];
            if v.as_object().is_some() {
                // All the way: a primitive value of undefined is not an argument left out
                held[i] = self.keeping(&mut held, |a| match hint {
                    Hint::String => a.to_string_safe(v).map(Value::from),
                    _ => a.to_number_safe(v).map(Value::from),
                })?;
            } else if matches!(v.kind(), ValueKind::Symbol(_)) || (hint == Hint::Number && matches!(v.kind(), ValueKind::BigInt(_))) {
                break;
            }
        }
        Ok(Primed { this: held[0], args: alloc::borrow::Cow::Owned(held.split_off(1)) })
    }

    pub fn to_integer_or_infinity(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let x = self.to_number(v)?;
        const I64_SAFE: f64 = 9_223_372_036_854_775_808.0;
        #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, reason = "magnitude below 2^63; dropping the fraction is intended")]
        Ok(if x.is_nan() {
            0.0
        } else if x.abs() < I64_SAFE {
            (x as i64) as f64
        } else {
            libm::trunc(x) + 0.0
        })
    }

    pub fn to_length(&mut self, v: Value<'scope>) -> Result<f64, Error> {
        let n = self.to_integer_or_infinity(v)?;
        Ok(n.clamp(0.0, MAX_SAFE_INTEGER))
    }
}
