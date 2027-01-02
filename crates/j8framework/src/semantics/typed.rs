use alloc::vec::Vec;

use num_bigint::BigInt;
use num_traits::ToPrimitive;

use super::numbers::index_of_number;
use crate::{ElementKind, Error, ErrorKind, Hint, JsObject, ObjectKind, Scope, Value, ViewData};

const TWO_32: f64 = 4_294_967_296.0;

const F16_BIAS: i32 = 15;

const F16_MANTISSA: u32 = 10;

const F16_EXP_MAX: u16 = 0x1f;

#[derive(Clone, Debug)]
pub enum Element {
    Number(f64),
    BigInt(BigInt),
}

#[inline]
fn modulo(x: f64, bits: u32) -> u64 {
    // What an i64 holds keeps its low bits in it, and nearly every number is one of those
    if x.abs() < 9e18 {
        #[expect(clippy::cast_possible_truncation, reason = "in the range, and meant to lose the fraction")]
        return (x as i64).cast_unsigned() & ((1 << bits) - 1);
    }
    modulo_of_large(x, bits)
}

#[cold]
fn modulo_of_large(x: f64, bits: u32) -> u64 {
    if !x.is_finite() {
        return 0;
    }
    let t = libm::trunc(x);
    let m = if bits == 32 { TWO_32 } else { f64::from(1u32 << bits) };
    let r = t - libm::floor(t / m) * m;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "already reduced modulo to [0, 2^bits)")]
    let r = r as u64;
    r
}

#[inline]
fn clamp_u8(x: f64) -> u8 {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the cast clamps, takes NaN for 0 and rounds down")]
    let n = x as u8;
    let over = x - f64::from(n);
    // Halves go to the even one
    if n < u8::MAX && (over > 0.5 || over == 0.5 && n % 2 == 1) { n + 1 } else { n }
}

pub fn f64_to_f16(x: f64) -> u16 {
    let bits = x.to_bits();
    let sign = u16::from(bits >> 63 != 0) << 15;
    if x.is_nan() {
        return sign | (F16_EXP_MAX << F16_MANTISSA) | 0x200;
    }
    let a = x.abs();
    if a == 0.0 {
        return sign;
    }
    if a >= 65520.0 {
        return sign | (F16_EXP_MAX << F16_MANTISSA);
    }
    let e = libm::floor(libm::log2(a));
    #[expect(clippy::cast_possible_truncation, reason = "the exponent is in [-1075, 16]")]
    let mut e = e as i32;
    if libm::ldexp(1.0, e) > a {
        e -= 1;
    } else if libm::ldexp(1.0, e + 1) <= a {
        e += 1;
    }
    let (unit_exp, normal) = if e < 1 - F16_BIAS { (-24, false) } else { (e - F16_MANTISSA.cast_signed(), true) };
    let scaled = libm::ldexp(a, -unit_exp);
    let mut m = libm::floor(scaled);
    let frac = scaled - m;
    if frac > 0.5 || (frac == 0.5 && m % 2.0 != 0.0) {
        m += 1.0;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the mantissa is at most 2^11")]
    let m = m as u32;
    if !normal {
        #[expect(clippy::cast_possible_truncation, reason = "at most 2^10")]
        return sign | m as u16;
    }
    let mut exp = e + F16_BIAS;
    let mut mant = m;
    if mant >= 1 << (F16_MANTISSA + 1) {
        mant >>= 1;
        exp += 1;
    }
    if exp >= i32::from(F16_EXP_MAX) {
        return sign | (F16_EXP_MAX << F16_MANTISSA);
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "exponent in [1, 30], mantissa 10 bits")]
    let r = sign | ((exp as u16) << F16_MANTISSA) | ((mant & ((1 << F16_MANTISSA) - 1)) as u16);
    r
}

pub fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (h >> F16_MANTISSA) & F16_EXP_MAX;
    let mant = f64::from(h & ((1 << F16_MANTISSA) - 1));
    match exp {
        0 => sign * libm::ldexp(mant, -24),
        F16_EXP_MAX if mant == 0.0 => sign * f64::INFINITY,
        F16_EXP_MAX => f64::NAN,
        _ => sign * libm::ldexp(1024.0 + mant, i32::from(exp) - F16_BIAS - 10),
    }
}

impl ElementKind {
    /// The element at `at`; none of a BigInt.
    ///
    /// # Safety
    /// There is an element of this kind, which may be unaligned.
    #[inline]
    unsafe fn read_number(self, at: *const u8) -> Option<f64> {
        // SAFETY: as of this
        unsafe { self.number_at(core::slice::from_raw_parts(at, self.size()), 0) }
    }

    /// Makes `x` the element at `at`; false, with nothing written, of a BigInt.
    ///
    /// # Safety
    /// As of [`Self::read_number`], and nobody has a reference to it.
    #[inline]
    unsafe fn write_number(self, at: *mut u8, x: f64) -> bool {
        // SAFETY: as of this
        unsafe { self.put_number_at(core::slice::from_raw_parts_mut(at, self.size()), 0, x) }
    }

    /// The element at byte `at` of `b`; none of a BigInt.
    #[inline]
    fn number_at(self, b: &[u8], at: usize) -> Option<f64> {
        let rest = b.get(at..)?;
        Some(match self {
            ElementKind::Int8 => f64::from(rest.first()?.cast_signed()),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => f64::from(*rest.first()?),
            ElementKind::Int16 => f64::from(i16::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Uint16 => f64::from(u16::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Int32 => f64::from(i32::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Uint32 => f64::from(u32::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Float16 => f16_to_f64(u16::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Float32 => f64::from(f32::from_le_bytes(*rest.first_chunk()?)),
            ElementKind::Float64 => f64::from_le_bytes(*rest.first_chunk()?),
            ElementKind::BigInt64 | ElementKind::BigUint64 => return None,
        })
    }

    /// Makes `x` the element at byte `at` of `b`; false, with nothing written, of a BigInt or past the end.
    #[inline]
    fn put_number_at(self, b: &mut [u8], at: usize, x: f64) -> bool {
        let Some(rest) = b.get_mut(at..) else { return false };
        #[inline]
        fn put<const N: usize>(to: &mut [u8], bytes: [u8; N]) -> bool {
            to.first_chunk_mut().map(|to| *to = bytes).is_some()
        }
        #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo, or meant to round")]
        match self {
            ElementKind::Int8 | ElementKind::Uint8 => put(rest, [modulo(x, 8) as u8]),
            ElementKind::Uint8Clamped => put(rest, [clamp_u8(x)]),
            ElementKind::Int16 | ElementKind::Uint16 => put(rest, (modulo(x, 16) as u16).to_le_bytes()),
            ElementKind::Int32 | ElementKind::Uint32 => put(rest, (modulo(x, 32) as u32).to_le_bytes()),
            ElementKind::Float16 => put(rest, f64_to_f16(x).to_le_bytes()),
            ElementKind::Float32 => put(rest, (x as f32).to_le_bytes()),
            ElementKind::Float64 => put(rest, x.to_le_bytes()),
            ElementKind::BigInt64 | ElementKind::BigUint64 => false,
        }
    }

    pub fn encode(self, v: &Element) -> Vec<u8> {
        let mut out = [0; 8];
        let n = self.encode_into(v, &mut out);
        out[..n].to_vec()
    }

    pub(crate) fn encode_into(self, v: &Element, out: &mut [u8; 8]) -> usize {
        let n = self.size();
        match (self, v) {
            (ElementKind::BigInt64 | ElementKind::BigUint64, Element::BigInt(b)) => {
                let w = Scope::wrap_bigint(b, 64, false);
                *out = w.to_u64().unwrap_or(0).to_le_bytes();
            }
            (_, Element::Number(x)) => {
                let x = *x;
                match self {
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int8 | ElementKind::Uint8 => out[0] = modulo(x, 8) as u8,
                    ElementKind::Uint8Clamped => out[0] = clamp_u8(x),
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int16 | ElementKind::Uint16 => out[..2].copy_from_slice(&(modulo(x, 16) as u16).to_le_bytes()),
                    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo")]
                    ElementKind::Int32 | ElementKind::Uint32 => out[..4].copy_from_slice(&(modulo(x, 32) as u32).to_le_bytes()),
                    ElementKind::Float16 => out[..2].copy_from_slice(&f64_to_f16(x).to_le_bytes()),
                    #[expect(clippy::cast_possible_truncation, reason = "Float32 is meant to round")]
                    ElementKind::Float32 => out[..4].copy_from_slice(&(x as f32).to_le_bytes()),
                    ElementKind::Float64 => *out = x.to_le_bytes(),
                    ElementKind::BigInt64 | ElementKind::BigUint64 => *out = [0; 8],
                }
            }
            (_, Element::BigInt(_)) => out[..n].fill(0),
        }
        n
    }

    pub fn decode(self, b: &[u8]) -> Element {
        let arr = |n: usize| {
            let mut x = [0u8; 8];
            x[..n].copy_from_slice(&b[..n]);
            x
        };
        match self {
            ElementKind::Int8 => Element::Number(f64::from(i8::from_le_bytes([b[0]]))),
            ElementKind::Uint8 | ElementKind::Uint8Clamped => Element::Number(f64::from(b[0])),
            ElementKind::Int16 => Element::Number(f64::from(i16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Uint16 => Element::Number(f64::from(u16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Int32 => Element::Number(f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Uint32 => Element::Number(f64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Float16 => Element::Number(f16_to_f64(u16::from_le_bytes([b[0], b[1]]))),
            ElementKind::Float32 => Element::Number(f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))),
            ElementKind::Float64 => Element::Number(f64::from_le_bytes(arr(8))),
            ElementKind::BigInt64 => Element::BigInt(BigInt::from(i64::from_le_bytes(arr(8)))),
            ElementKind::BigUint64 => Element::BigInt(BigInt::from(u64::from_le_bytes(arr(8)))),
        }
    }
}

pub(super) fn canonical_numeric(key: &str) -> Option<f64> {
    if key == "-0" {
        return Some(-0.0);
    }
    let first = key.as_bytes().first()?;
    if !(first.is_ascii_digit() || *first == b'-' || key == "Infinity" || key == "NaN") {
        return None;
    }
    let n = crate::parse_number(key);
    (ryu_js::Buffer::new().format(n) == key).then_some(n)
}

impl<'scope> Scope<'scope, '_> {
    pub fn buffer_is_immutable(buffer: JsObject<'scope>) -> bool {
        matches!(&buffer.borrow().kind, ObjectKind::ArrayBuffer(b) if b.is_immutable())
    }

    pub fn require_mutable_buffer(&self, buffer: JsObject<'scope>) -> Result<(), Error> {
        if Self::buffer_is_immutable(buffer) {
            return Err(self.throw(ErrorKind::Type, "Cannot write to an immutable ArrayBuffer"));
        }
        Ok(())
    }

    pub fn buffer_len(buffer: JsObject<'scope>) -> Option<usize> {
        match &buffer.borrow().kind {
            ObjectKind::ArrayBuffer(b) => b.bytes().map(crate::Backing::len),
            _ => None,
        }
    }

    pub fn view_length(view: &ViewData<'scope>, size: usize) -> Option<usize> {
        Self::length_in(view, size, Self::buffer_len(view.buffer)?)
    }

    fn length_in(view: &ViewData<'scope>, size: usize, len: usize) -> Option<usize> {
        if view.offset > len {
            return None;
        }
        match view.length {
            Some(n) => (view.offset + n * size <= len).then_some(n),
            None => Some((len - view.offset) / size),
        }
    }

    fn index_in(view: &ViewData<'scope>, size: usize, len: usize, i: f64) -> Option<usize> {
        if i != libm::trunc(i) || (i == 0.0 && i.is_sign_negative()) || i < 0.0 {
            return None;
        }
        let len = Self::length_in(view, size, len)?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be a non-negative integer")]
        let n = i as usize;
        (i < 9_007_199_254_740_992.0 && n < len).then_some(n)
    }

    pub fn typed_array(o: JsObject<'scope>) -> Option<(ElementKind, ViewData<'scope>)> {
        if o.is_plain() {
            return None;
        }
        match o.borrow().kind {
            ObjectKind::TypedArray(k, v) => Some((k, v)),
            _ => None,
        }
    }

    fn valid_index(o: JsObject<'scope>, i: f64) -> Option<usize> {
        let (k, v) = Self::typed_array(o)?;
        Self::index_in(&v, k.size(), Self::buffer_len(v.buffer)?, i)
    }

    pub fn element_value(&self, e: Element) -> Value<'scope> {
        match e {
            Element::Number(x) => x.into(),
            Element::BigInt(b) => self.bigint(b),
        }
    }

    /// What `o`, a typed array of numbers, has at `i`; `None` of anything else and where it has nothing.
    #[inline]
    pub fn typed_number(o: JsObject<'scope>, i: f64) -> Option<f64> {
        let i = index_of_number(i)? as usize;
        if let Some(view) = o.get().typed_view()
            && let Some(at) = view.at(i, false)
        {
            // SAFETY: an element of its kind is there
            return unsafe { view.kind.read_number(at) };
        }
        let (k, view) = Self::typed_array(o)?;
        let buffer = view.buffer.borrow();
        let ObjectKind::ArrayBuffer(b) = &buffer.kind else { return None };
        let bytes = b.bytes()?;
        (i < Self::length_in(&view, k.size(), bytes.len())?).then(|| k.number_at(bytes, view.offset + i * k.size()))?
    }

    /// Makes `x` what `o`, a typed array of numbers, has at `i`; false, with nothing changed, when that is not all there
    /// is to it.
    #[inline]
    pub fn typed_put_number(&self, o: JsObject<'scope>, i: f64, x: f64) -> bool {
        let Some(i) = index_of_number(i) else { return false };
        if let Some(view) = o.get().typed_view()
            && let Some(at) = view.at(i as usize, true)
        {
            // SAFETY: an element of its kind is there, and nobody else of this agent looks at the bytes now
            return unsafe { view.kind.write_number(at, x) };
        }
        let Some((k, view)) = Self::typed_array(o) else { return false };
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return false };
        let Some(bytes) = b.bytes_mut() else { return false };
        let i = i as usize;
        Self::length_in(&view, k.size(), bytes.len()).is_some_and(|n| i < n) && k.put_number_at(bytes, view.offset + i * k.size(), x)
    }

    pub fn typed_get(&self, o: JsObject<'scope>, i: f64) -> Option<Value<'scope>> {
        let (k, v) = Self::typed_array(o)?;
        self.typed_load(k, &v, i)
    }

    pub(crate) fn typed_load(&self, k: ElementKind, view: &ViewData<'scope>, i: f64) -> Option<Value<'scope>> {
        let e = {
            let buffer = view.buffer.borrow();
            let ObjectKind::ArrayBuffer(b) = &buffer.kind else { return None };
            let bytes = b.bytes()?;
            let at = view.offset + Self::index_in(view, k.size(), bytes.len(), i)? * k.size();
            k.decode(bytes.get(at..at + k.size())?)
        };
        Some(self.element_value(e))
    }

    pub(crate) fn typed_store_number(&self, k: ElementKind, view: &ViewData<'scope>, i: f64, x: f64) -> bool {
        debug_assert!(!k.is_bigint(), "a Number goes into a typed array of numbers");
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return true };
        if b.is_immutable() {
            return false;
        }
        let Some(bytes) = b.bytes_mut() else { return true };
        if let Some(n) = Self::index_in(view, k.size(), bytes.len(), i) {
            let mut e = [0; 8];
            let size = k.encode_into(&Element::Number(x), &mut e);
            let at = view.offset + n * k.size();
            if let Some(dst) = bytes.get_mut(at..at + size) {
                dst.copy_from_slice(&e[..size]);
            }
        }
        true
    }

    pub fn read_raw(buffer: JsObject<'scope>, at: usize, k: ElementKind) -> Option<Element> {
        match &buffer.borrow().kind {
            ObjectKind::ArrayBuffer(b) => b.bytes().and_then(|bytes| bytes.get(at..at + k.size())).map(|s| k.decode(s)),
            _ => None,
        }
    }

    pub fn write_raw(&self, buffer: JsObject<'scope>, at: usize, k: ElementKind, e: &Element) {
        let mut bytes = [0; 8];
        let n = k.encode_into(e, &mut bytes);
        if let ObjectKind::ArrayBuffer(b) = &mut buffer.borrow_mut(self.mc).kind
            && let Some(dst) = b.bytes_mut().and_then(|x| x.get_mut(at..at + n))
        {
            dst.copy_from_slice(&bytes[..n]);
        }
    }

    pub fn to_element(&mut self, k: ElementKind, v: Value<'scope>) -> Result<Element, Error> {
        if k.is_bigint() { Ok(Element::BigInt(self.to_bigint(v)?)) } else { Ok(Element::Number(self.to_number(v)?)) }
    }

    /// [`Self::typed_set`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn typed_set_safe(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        if v.as_object().is_none() {
            return self.typed_set(o, i, v);
        }
        let Some((_, view)) = Self::typed_array(o) else { return Ok(()) };
        self.require_mutable_buffer(view.buffer)?;
        let mut held = [o.into()];
        let v = self.keeping(&mut held, |a| a.to_primitive_safe(v, Hint::Number))?;
        let Some(o) = held[0].as_object() else { unreachable!("held as an object") };
        self.typed_set(o, i, v)
    }

    pub fn typed_set(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        let Some((k, view)) = Self::typed_array(o) else { return Ok(()) };
        self.require_mutable_buffer(view.buffer)?;
        let e = self.to_element(k, v)?;
        if let Some(n) = Self::valid_index(o, i)
            && let Some((k, view)) = Self::typed_array(o)
        {
            self.write_raw(view.buffer, view.offset + n * k.size(), k, &e);
        }
        Ok(())
    }

    pub(crate) fn typed_is_immutable(o: JsObject<'scope>) -> bool {
        Self::typed_array(o).is_some_and(|(_, view)| Self::buffer_is_immutable(view.buffer))
    }

    pub(super) fn view_has(kind: ElementKind, view: &ViewData<'scope>, i: f64) -> bool {
        Self::buffer_len(view.buffer).and_then(|len| Self::index_in(view, kind.size(), len, i)).is_some()
    }
}
