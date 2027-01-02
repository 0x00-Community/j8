//! Making and joining strings.

use super::errors::ErrorKind;
use super::numbers::{integer_digits, number_text};
use super::operators::BinaryOp;
use crate::ValueKind;
use crate::{Error, JsString, Scope, Value};

impl<'scope> Scope<'scope, '_> {
    pub fn unit_string(&self, u: u16) -> JsString<'scope> {
        match self.context.chars.get(usize::from(u)) {
            Some(&s) => s,
            None => self.string_units(&[u]),
        }
    }

    pub fn string(&self, s: &str) -> JsString<'scope> {
        crate::JsStr::alloc(self.mc, s)
    }

    /// The string whose name is `name`, see [`crate::JsStr::name`].
    pub fn name_string(&self, name: &str) -> JsString<'scope> {
        crate::JsStr::named_by(self.mc, name)
    }

    /// A string from text a program built (it may be arbitrarily long): a RangeError past [`crate::MAX_STRING_LENGTH`] code units or when the heap
    /// cannot hold it, where [`Scope::string`] would panic.
    pub fn try_string(&self, s: &str) -> Result<JsString<'scope>, Error> {
        self.work_on(s.len())?;
        crate::JsStr::try_alloc(self.mc, s).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// As [`Scope::try_string`] for text put together from names, see [`crate::JsStr::name`]: halves of a surrogate pair that meet are
    /// one character again.
    pub fn try_name_string(&self, name: &str) -> Result<JsString<'scope>, Error> {
        self.work_on(name.len())?;
        crate::JsStr::try_named_by(self.mc, name).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// As [`Scope::try_string`] for UTF-16 code units.
    pub fn try_string_units(&self, units: &[u16]) -> Result<JsString<'scope>, Error> {
        self.work_on(size_of_val(units))?;
        crate::JsStr::try_alloc_units(self.mc, units).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// `a + b` for two strings: a RangeError past [`crate::MAX_STRING_LENGTH`] code units or when the heap cannot hold it.
    pub fn concat_strings(&self, a: JsString<'scope>, b: JsString<'scope>) -> Result<JsString<'scope>, Error> {
        crate::JsStr::try_concat(self.mc, a, b).map_err(|crate::StringTooLong| self.string_too_long())
    }

    /// The RangeError for a string that cannot be made.
    #[cold]
    pub fn string_too_long(&self) -> Error {
        self.throw(ErrorKind::Range, "Invalid string length")
    }

    pub fn slice_units(&self, of: JsString<'scope>, r: core::ops::Range<usize>) -> JsString<'scope> {
        crate::JsStr::slice_units(self.mc, of, r)
    }

    pub fn string_units(&self, units: &[u16]) -> JsString<'scope> {
        crate::JsStr::alloc_units(self.mc, units)
    }

    pub fn string_from(&self, text: &str, ascii: bool) -> JsString<'scope> {
        crate::JsStr::alloc_known(self.mc, text, ascii)
    }

    pub fn piece(&self, of: JsString<'scope>, piece: &str) -> JsString<'scope> {
        crate::JsStr::piece(self.mc, of, piece)
    }

    /// `lhs + rhs` when one is a string and the other a primitive that needs no conversion: None for other operands, a RangeError when the result
    /// would be too long.
    #[inline]
    pub(crate) fn try_concat(&self, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let made = match (lhs.kind(), rhs.kind()) {
            (ValueKind::String(a), ValueKind::String(b)) => crate::JsStr::try_concat(self.mc, a, b),
            (ValueKind::String(s), ValueKind::Number(x)) => self.concat_number(s, x, false),
            (ValueKind::Number(x), ValueKind::String(s)) => self.concat_number(s, x, true),
            (ValueKind::String(s), _) => match Self::primitive_bytes(rhs) {
                Some(t) => crate::JsStr::try_concat_ascii(self.mc, s, t, false),
                None => return Ok(None),
            },
            (_, ValueKind::String(s)) => match Self::primitive_bytes(lhs) {
                Some(t) => crate::JsStr::try_concat_ascii(self.mc, s, t, true),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        match made {
            Ok(s) => Ok(Some(Value::String(s))),
            Err(crate::StringTooLong) => Err(self.string_too_long()),
        }
    }

    fn primitive_bytes(v: Value<'scope>) -> Option<&'static [u8]> {
        match v.kind() {
            ValueKind::Bool(true) => Some(b"true"),
            ValueKind::Bool(false) => Some(b"false"),
            ValueKind::Null => Some(b"null"),
            ValueKind::Undefined | ValueKind::Uninit => Some(b"undefined"),
            _ => None,
        }
    }

    #[inline]
    pub fn concat_add(&mut self, lhs: Value<'scope>, rhs: Value<'scope>) -> Result<(Value<'scope>, bool), Error> {
        if let (Some(x), Some(y)) = (lhs.as_number(), rhs.as_number()) {
            return Ok((Value::Number(x + y), true));
        }
        if let Some(v) = self.try_concat(lhs, rhs)? {
            return Ok((v, true));
        }
        let keep = lhs.as_object().is_none() && rhs.as_object().is_none();
        Ok((self.binary(BinaryOp::Add, lhs, rhs)?, keep))
    }

    #[inline]
    fn concat_number(&self, s: JsString<'scope>, x: f64, number_first: bool) -> Result<JsString<'scope>, crate::StringTooLong> {
        let mut buf = [0u8; 20];
        if let Some(digits) = integer_digits(x, &mut buf) {
            return crate::JsStr::try_concat_ascii(self.mc, s, digits, number_first);
        }
        self.concat_number_slow(s, x, number_first)
    }

    #[cold]
    #[inline(never)]
    fn concat_number_slow(&self, s: JsString<'scope>, x: f64, number_first: bool) -> Result<JsString<'scope>, crate::StringTooLong> {
        let digits = number_text(x);
        crate::JsStr::try_concat_ascii(self.mc, s, digits.as_str().as_bytes(), number_first)
    }

    pub fn constant_string(&self, strings: ConstantStringsKey, slot: u32, text: &str) -> JsString<'scope> {
        if let [b] = text.as_bytes()
            && *b < 128
        {
            return self.context.chars[usize::from(*b)];
        }
        if text.is_empty() {
            return self.context.empty;
        }
        self.intern_constant(strings, slot, || self.string(text))
    }

    pub fn constant_units(&self, strings: ConstantStringsKey, slot: u32, units: &[u16]) -> JsString<'scope> {
        if let &[u] = units
            && u < 128
        {
            return self.context.chars[usize::from(u)];
        }
        if units.is_empty() {
            return self.context.empty;
        }
        self.intern_constant(strings, slot, || self.string_units(units))
    }

    /// The string of constant `slot`, kept in the function's [`ConstantStrings`] from its first load.
    fn intern_constant(&self, strings: ConstantStringsKey, slot: u32, make: impl FnOnce() -> JsString<'scope>) -> JsString<'scope> {
        let strings = unsafe { strings.0.get::<ConstantStrings<'scope>>() };
        let Some(cell) = strings.0.get(slot as usize) else { return make() };
        if let Some(s) = cell.get() {
            return s;
        }
        let s = make();
        cell.set(self.mc.gc_scope(), Some(s));
        s
    }
}

/// The strings of one function's string constants, a slot per constant, each made on the first load of its constant.
/// The function holds it, as a handle, so the strings live as long as its code.
pub struct ConstantStrings<'scope>(alloc::boxed::Box<[crate::GcSlot<'scope, crate::JsStr<'scope>>]>);

impl ConstantStrings<'_> {
    /// Strings for a function of `constants` constants, for [`Scope::constant_string`].
    pub fn alloc(mc: &crate::Mutation<'_>, constants: usize) -> ConstantStringsKey {
        ConstantStringsKey(crate::Code::new(mc.gc_scope().alloc_handle(ConstantStrings((0..constants).map(|_| crate::GcSlot::default()).collect()))))
    }
}

unsafe impl crate::Trace for ConstantStrings<'_> {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.0.iter().for_each(|s| s.trace(t));
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.0.iter_mut().for_each(|s| s.relocate(t));
    }
}

/// A function's [`ConstantStrings`]: what it keeps, and traces, to hold them.
#[derive(Clone, Copy, Debug)]
pub struct ConstantStringsKey(crate::Code);

unsafe impl crate::Trace for ConstantStringsKey {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.0.trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.0.relocate(t);
    }
}
