use alloc::vec::Vec;

use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::{ElementKind, Error, ErrorKind, JsObject, Key, ObjectKind, Scope, Value, ViewData};

const TWO_32: f64 = 4_294_967_296.0;

const F16_BIAS: i32 = 15;

const F16_MANTISSA: u32 = 10;

const F16_EXP_MAX: u16 = 0x1f;

#[derive(Clone, Debug)]
pub enum Element {
    Number(f64),
    BigInt(BigInt),
}

fn modulo(x: f64, bits: u32) -> u64 {
    const EXACT: f64 = 9_007_199_254_740_992.0;
    if x.abs() < EXACT {
        #[expect(clippy::cast_possible_truncation, reason = "checked to be in range; toward zero, as the specification has it")]
        let n = x as i64;
        return n.cast_unsigned() & ((1 << bits) - 1);
    }
    if !x.is_finite() {
        return 0;
    }
    let t = crate::rounding::trunc(x);
    let m = if bits == 32 { TWO_32 } else { f64::from(1u32 << bits) };
    let r = t - crate::rounding::floor(t / m) * m;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "already reduced modulo to [0, 2^bits)")]
    let r = r as u64;
    r
}

fn clamp_u8(x: f64) -> u8 {
    if x.is_nan() || x <= 0.0 {
        return 0;
    }
    if x >= 255.0 {
        return 255;
    }
    let f = crate::rounding::floor(x);
    let up = f + 0.5 < x || (f + 0.5 == x && f % 2.0 != 0.0);
    let r = if up { f + 1.0 } else { f };
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "already clamped to [0, 255]")]
    let r = r as u8;
    r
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
    let e = crate::rounding::floor(libm::log2(a));
    #[expect(clippy::cast_possible_truncation, reason = "the exponent is in [-1075, 16]")]
    let mut e = e as i32;
    if libm::ldexp(1.0, e) > a {
        e -= 1;
    } else if libm::ldexp(1.0, e + 1) <= a {
        e += 1;
    }
    let (unit_exp, normal) = if e < 1 - F16_BIAS { (-24, false) } else { (e - F16_MANTISSA.cast_signed(), true) };
    let scaled = libm::ldexp(a, -unit_exp);
    let mut m = crate::rounding::floor(scaled);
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
    pub fn encode(self, v: &Element) -> Vec<u8> {
        let mut out = [0; 8];
        let n = self.encode_into(v, &mut out);
        out[..n].to_vec()
    }

    pub fn encode_into(self, v: &Element, out: &mut [u8; 8]) -> usize {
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

    /// The number at `i` in elements of this kind
    #[inline]
    fn number_in(self, bytes: &[u8], i: usize) -> Option<f64> {
        #[inline]
        fn at<const N: usize>(bytes: &[u8], i: usize) -> Option<[u8; N]> {
            bytes.get(i.checked_mul(N)?..)?.first_chunk().copied()
        }
        Some(match self {
            Self::Int8 => f64::from(i8::from_le_bytes(at(bytes, i)?)),
            Self::Uint8 | Self::Uint8Clamped => f64::from(*bytes.get(i)?),
            Self::Int16 => f64::from(i16::from_le_bytes(at(bytes, i)?)),
            Self::Uint16 => f64::from(u16::from_le_bytes(at(bytes, i)?)),
            Self::Int32 => f64::from(i32::from_le_bytes(at(bytes, i)?)),
            Self::Uint32 => f64::from(u32::from_le_bytes(at(bytes, i)?)),
            Self::Float16 => f16_to_f64(u16::from_le_bytes(at(bytes, i)?)),
            Self::Float32 => f64::from(f32::from_le_bytes(at(bytes, i)?)),
            Self::Float64 => f64::from_le_bytes(at(bytes, i)?),
            Self::BigInt64 | Self::BigUint64 => return None,
        })
    }

    /// Writes the number `x` at `i` in elements of this kind; whether it did
    #[inline]
    #[expect(clippy::cast_possible_truncation, reason = "already reduced modulo, and Float32 is meant to round")]
    fn put_number(self, bytes: &mut [u8], i: usize, x: f64) -> bool {
        #[inline]
        fn put<const N: usize>(bytes: &mut [u8], i: usize, e: [u8; N]) -> bool {
            let to = i.checked_mul(N).and_then(|at| bytes.get_mut(at..)).and_then(<[u8]>::first_chunk_mut);
            to.is_some_and(|to| {
                *to = e;
                true
            })
        }
        match self {
            Self::Int8 | Self::Uint8 => put(bytes, i, [modulo(x, 8) as u8]),
            Self::Uint8Clamped => put(bytes, i, [clamp_u8(x)]),
            Self::Int16 | Self::Uint16 => put(bytes, i, (modulo(x, 16) as u16).to_le_bytes()),
            Self::Int32 | Self::Uint32 => put(bytes, i, (modulo(x, 32) as u32).to_le_bytes()),
            Self::Float16 => put(bytes, i, f64_to_f16(x).to_le_bytes()),
            Self::Float32 => put(bytes, i, (x as f32).to_le_bytes()),
            Self::Float64 => put(bytes, i, x.to_le_bytes()),
            Self::BigInt64 | Self::BigUint64 => false,
        }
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

pub fn canonical_numeric(key: &str) -> Option<f64> {
    if key == "-0" {
        return Some(-0.0);
    }
    let first = key.as_bytes().first()?;
    if !(first.is_ascii_digit() || *first == b'-' || key == "Infinity" || key == "NaN") {
        return None;
    }
    let n = crate::ops::parse_number(key);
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
        if i != crate::rounding::trunc(i) || (i == 0.0 && i.is_sign_negative()) || i < 0.0 {
            return None;
        }
        let len = Self::length_in(view, size, len)?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be a non-negative integer")]
        let n = i as usize;
        (i < 9_007_199_254_740_992.0 && n < len).then_some(n)
    }

    pub fn typed_array(o: JsObject<'scope>) -> Option<(ElementKind, ViewData<'scope>)> {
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

    /// The number at `i` of a typed array of numbers; `None` where the general way has to say what there is
    #[inline]
    pub fn typed_number(o: JsObject<'scope>, i: usize) -> Option<f64> {
        let state = o.state()?;
        let ObjectKind::TypedArray(k, view) = &state.kind else { return None };
        let buffer = view.buffer.state()?;
        let ObjectKind::ArrayBuffer(b) = &buffer.kind else { return None };
        let bytes: &[u8] = b.bytes()?;
        if i >= Self::length_in(view, k.size(), bytes.len())? {
            return None;
        }
        k.number_in(bytes.get(view.offset..)?, i)
    }

    /// Writes the number `x` at `i` of a typed array of numbers; whether it did
    #[inline]
    pub fn set_typed_number(&self, o: JsObject<'scope>, i: usize, x: f64) -> bool {
        let Some(state) = o.state() else { return false };
        let ObjectKind::TypedArray(k, view) = state.kind else { return false };
        let mut buffer = view.buffer.borrow_mut(self.mc);
        let ObjectKind::ArrayBuffer(b) = &mut buffer.kind else { return false };
        let Some(bytes) = b.bytes_mut() else { return false };
        let bytes: &mut [u8] = bytes;
        if Self::length_in(&view, k.size(), bytes.len()).is_none_or(|len| i >= len) {
            return false;
        }
        bytes.get_mut(view.offset..).is_some_and(|bytes| k.put_number(bytes, i, x))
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

    pub(crate) fn typed_numeric(o: JsObject<'scope>, key: Key<'_, 'scope>) -> Option<f64> {
        let Key::Str(k) = key else { return None };
        if o.is_plain() || !matches!(o.borrow().kind, ObjectKind::TypedArray(..)) {
            return None;
        }
        canonical_numeric(k)
    }

    pub(crate) fn typed_has(o: JsObject<'scope>, i: f64) -> bool {
        Self::valid_index(o, i).is_some()
    }
}
