//! The binary, comparison and unary operators, and `instanceof`.

use super::convert::Hint;
use super::errors::ErrorKind;
use super::numbers::{modulo_u32, pow, remainder, to_int32};
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Error, Numeric, ObjectKind, Scope, Value};
use alloc::format;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Exp,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
}

pub trait Numbers {
    type Output;
    fn numbers(self, a: f64, b: f64) -> Self::Output;
}

impl Numbers for BinaryOp {
    type Output = f64;

    #[expect(clippy::inline_always, reason = "measured: left to LLVM it stays a call with a jump table in the interpreter loop")]
    #[inline(always)]
    fn numbers(self, a: f64, b: f64) -> f64 {
        match self {
            BinaryOp::Add => a + b,
            BinaryOp::Sub => a - b,
            BinaryOp::Mul => a * b,
            BinaryOp::Div => a / b,
            BinaryOp::Rem => remainder(a, b),
            BinaryOp::Exp => pow(a, b),
            BinaryOp::BitAnd => f64::from(to_int32(a) & to_int32(b)),
            BinaryOp::BitOr => f64::from(to_int32(a) | to_int32(b)),
            BinaryOp::BitXor => f64::from(to_int32(a) ^ to_int32(b)),
            BinaryOp::Shl => f64::from(to_int32(a).wrapping_shl(modulo_u32(b) & 31)),
            BinaryOp::Shr => f64::from(to_int32(a).wrapping_shr(modulo_u32(b) & 31)),
            BinaryOp::UShr => f64::from(modulo_u32(a) >> (modulo_u32(b) & 31)),
        }
    }
}

impl Numbers for CompareOp {
    type Output = bool;

    #[inline]
    fn numbers(self, a: f64, b: f64) -> bool {
        match self {
            CompareOp::Eq | CompareOp::StrictEq => a == b,
            CompareOp::Ne | CompareOp::StrictNe => a != b,
            CompareOp::Lt => a < b,
            CompareOp::Gt => a > b,
            CompareOp::Le => a <= b,
            CompareOp::Ge => a >= b,
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn par(&self) -> crate::Par<'_> {
        crate::Par(self.platform)
    }

    pub fn binary(&mut self, op: BinaryOp, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<Value<'scope>, Error> {
        if let (ValueKind::Number(a), ValueKind::Number(b)) = (lhs.kind(), rhs.kind()) {
            return Ok(op.numbers(a, b).into());
        }
        let (l, r) = if op == BinaryOp::Add {
            if let Some(v) = self.try_concat(lhs, rhs)? {
                return Ok(v);
            }
            let (l, r) = (self.to_primitive(lhs, Hint::Default)?, self.to_primitive(rhs, Hint::Default)?);
            if let Some(v) = self.try_concat(l, r)? {
                return Ok(v);
            }
            if matches!(l.kind(), ValueKind::String(_)) || matches!(r.kind(), ValueKind::String(_)) {
                let (a, b) = (self.to_string(l)?, self.to_string(r)?);
                return Ok(Value::String(self.concat_strings(a, b)?));
            }
            (l, r)
        } else {
            (lhs, rhs)
        };
        let ln = self.to_numeric(l)?;
        let rn = self.to_numeric(r)?;
        let (a, b) = match (ln, rn) {
            (Numeric::Number(a), Numeric::Number(b)) => (a, b),
            (Numeric::BigInt(a), Numeric::BigInt(b)) => return self.bigint_binary(op, &a.0, &b.0),
            _ => return Err(self.throw(ErrorKind::Type, "Cannot mix BigInt and other types, use explicit conversions")),
        };
        Ok(op.numbers(a, b).into())
    }

    /// Both operands made primitive, the left one first.
    fn primitives_safe(&mut self, lhs: Value<'scope>, rhs: Value<'scope>, hint: Hint) -> Result<(Value<'scope>, Value<'scope>), Error> {
        let mut held = [rhs];
        let l = self.keeping(&mut held, |a| a.to_primitive_safe(lhs, hint))?;
        let [rhs] = held;
        let mut held = [l];
        let r = self.keeping(&mut held, |a| a.to_primitive_safe(rhs, hint))?;
        Ok((held[0], r))
    }

    /// See [`Self::to_primitive_safe`].
    pub fn binary_safe(&mut self, op: BinaryOp, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<Value<'scope>, Error> {
        if lhs.as_object().is_none() && rhs.as_object().is_none() {
            return self.binary(op, lhs, rhs);
        }
        if op == BinaryOp::Add {
            let (l, r) = self.primitives_safe(lhs, rhs, Hint::Default)?;
            return self.binary(op, l, r);
        }
        // The left operand is a number, or none, before the right one is looked at
        let mut held = [rhs];
        let l = self.keeping(&mut held, |a| a.to_numeric_safe(lhs))?;
        let [rhs] = held;
        let mut held = [l.into()];
        let r = self.keeping(&mut held, |a| a.to_primitive_safe(rhs, Hint::Number))?;
        self.binary(op, held[0], r)
    }

    /// See [`Self::to_primitive_safe`].
    pub fn compare_safe(&mut self, op: CompareOp, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<bool, Error> {
        let objects = (lhs.as_object().is_some(), rhs.as_object().is_some());
        let (l, r) = match op {
            CompareOp::StrictEq | CompareOp::StrictNe => (lhs, rhs),
            // Two objects are compared as they are, and none is equal to null
            CompareOp::Eq | CompareOp::Ne if objects.0 == objects.1 || lhs.is_nullish() || rhs.is_nullish() => (lhs, rhs),
            CompareOp::Eq | CompareOp::Ne => self.primitives_safe(lhs, rhs, Hint::Default)?,
            _ if objects == (false, false) => (lhs, rhs),
            _ => self.primitives_safe(lhs, rhs, Hint::Number)?,
        };
        self.compare(op, l, r)
    }

    /// See [`Self::to_primitive_safe`].
    pub fn unary_safe(&mut self, op: UnaryOp, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let v = match op {
            UnaryOp::Neg | UnaryOp::Plus | UnaryOp::BitNot => self.to_primitive_safe(v, Hint::Number)?,
            UnaryOp::Not | UnaryOp::Typeof | UnaryOp::Void => v,
        };
        self.unary(op, v)
    }

    pub fn loose_equals(&mut self, a: Value<'scope>, b: Value<'scope>) -> Result<bool, Error> {
        Ok(match (a.kind(), b.kind()) {
            _ if a.is_nullish() && b.is_nullish() => true,
            (ValueKind::Undefined | ValueKind::Null, _) | (_, ValueKind::Undefined | ValueKind::Null) => false,
            (ValueKind::Object(_), ValueKind::Object(_)) | (ValueKind::Symbol(_), ValueKind::Symbol(_)) => a == b,
            (ValueKind::Object(_), _) => {
                let p = self.to_primitive(a, Hint::Default)?;
                return self.loose_equals(p, b);
            }
            (_, ValueKind::Object(_)) => {
                let p = self.to_primitive(b, Hint::Default)?;
                return self.loose_equals(a, p);
            }
            (ValueKind::Symbol(_), _) | (_, ValueKind::Symbol(_)) => false,
            (ValueKind::BigInt(x), ValueKind::BigInt(y)) => x.0 == y.0,
            (ValueKind::BigInt(x), ValueKind::String(s)) | (ValueKind::String(s), ValueKind::BigInt(x)) => self.read_bigint(&s)?.is_some_and(|y| x.0 == y),
            (ValueKind::BigInt(x), _) | (_, ValueKind::BigInt(x)) => {
                let other = if matches!(a.kind(), ValueKind::BigInt(_)) { b } else { a };
                let n = self.to_number(other)?;
                Self::cmp_bigint_number(&x.0, n) == Some(core::cmp::Ordering::Equal)
            }
            (ValueKind::Number(_), ValueKind::String(_)) | (ValueKind::String(_), ValueKind::Number(_)) | (ValueKind::Bool(_), _) | (_, ValueKind::Bool(_)) => {
                self.to_number(a)? == self.to_number(b)?
            }
            _ => a == b,
        })
    }

    pub fn compare(&mut self, op: CompareOp, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<bool, Error> {
        if let (ValueKind::Number(a), ValueKind::Number(b)) = (lhs.kind(), rhs.kind()) {
            return Ok(op.numbers(a, b));
        }
        Ok(match op {
            CompareOp::Eq => self.loose_equals(lhs, rhs)?,
            CompareOp::Ne => !self.loose_equals(lhs, rhs)?,
            CompareOp::StrictEq => lhs == rhs,
            CompareOp::StrictNe => lhs != rhs,
            CompareOp::Lt | CompareOp::Gt | CompareOp::Le | CompareOp::Ge => {
                let (l, r) = (self.to_primitive(lhs, Hint::Number)?, self.to_primitive(rhs, Hint::Number)?);
                if let (ValueKind::String(a), ValueKind::String(b)) = (l.kind(), r.kind()) {
                    let ord = a.encode_utf16().cmp(b.encode_utf16());
                    return Ok(match op {
                        CompareOp::Lt => ord.is_lt(),
                        CompareOp::Gt => ord.is_gt(),
                        CompareOp::Le => ord.is_le(),
                        _ => ord.is_ge(),
                    });
                }
                let Some(ord) = self.numeric_order(l, r)? else { return Ok(false) };
                match op {
                    CompareOp::Lt => ord.is_lt(),
                    CompareOp::Gt => ord.is_gt(),
                    CompareOp::Le => ord.is_le(),
                    _ => ord.is_ge(),
                }
            }
        })
    }

    pub fn unary(&mut self, op: UnaryOp, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        Ok(match op {
            UnaryOp::Neg => match self.to_numeric(v)? {
                Numeric::Number(x) => (-x).into(),
                Numeric::BigInt(b) => self.try_bigint(-&b.0)?,
            },
            UnaryOp::Plus => self.to_number(v)?.into(),
            UnaryOp::Not => (!self.to_boolean(v)).into(),
            UnaryOp::BitNot => match self.to_numeric(v)? {
                Numeric::Number(x) => f64::from(!modulo_u32(x).cast_signed()).into(),
                Numeric::BigInt(b) => self.try_bigint(!&b.0)?,
            },
            UnaryOp::Typeof => self.string(self.type_of(v)).into(),
            UnaryOp::Void => Value::Undefined,
        })
    }

    pub fn instance_of(&mut self, v: Value<'scope>, f: Value<'scope>) -> Result<bool, Error> {
        self.instance_of_in(v, f, false)
    }

    /// [`Self::instance_of`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn instance_of_safe(&mut self, v: Value<'scope>, f: Value<'scope>) -> Result<bool, Error> {
        self.instance_of_in(v, f, true)
    }

    fn instance_of_in(&mut self, v: Value<'scope>, f: Value<'scope>, safe: bool) -> Result<bool, Error> {
        if f.as_object().is_none() {
            let what = self.describe(f);
            return Err(self.throw(ErrorKind::Type, &format!("Right-hand side of 'instanceof' is not an object: {what}")));
        }
        let h = self.get_symbol(f, self.context.symbols.has_instance, f)?;
        if !h.is_nullish() {
            let r = self.call_in(h, f, &[v], safe)?;
            return Ok(self.to_boolean(r));
        }
        if !self.is_callable(f) {
            return Err(self.throw(ErrorKind::Type, "Right-hand side of 'instanceof' is not callable"));
        }
        self.ordinary_has_instance(f, v)
    }

    pub fn ordinary_has_instance(&mut self, f: Value<'scope>, v: Value<'scope>) -> Result<bool, Error> {
        if !self.is_callable(f) {
            return Ok(false);
        }
        if let Some(o) = f.as_object()
            && o.has_data()
            && let ObjectKind::Bound(b) = &o.borrow().kind
        {
            let target = b.target;
            return self.instance_of(v, target);
        }
        let Some(o) = v.as_object() else { return Ok(false) };
        let Some(proto) = (self.get_named(f, "prototype")?).as_object() else {
            return Err(self.throw(ErrorKind::Type, "Function has non-object prototype in instanceof check"));
        };
        let mut cur = self.get_prototype_of(o)?;
        while let Some(c) = cur {
            if ScopeLocal::ptr_eq(c, proto) {
                return Ok(true);
            }
            cur = self.get_prototype_of(c)?;
        }
        Ok(false)
    }
}
