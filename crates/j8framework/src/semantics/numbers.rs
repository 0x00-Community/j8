//! Numbers: parsing, printing, integer conversion and array indices.

pub(super) const TWO_POW_32: f64 = 4_294_967_296.0;

pub(super) const MAX_INDEX: f64 = 4_294_967_294.0;

pub(crate) fn parse_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
    match t {
        "" => 0.0,
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => {
            let radix = match t.get(..2) {
                Some("0x" | "0X") => 16,
                Some("0o" | "0O") => 8,
                Some("0b" | "0B") => 2,
                _ => 10,
            };
            if radix == 10 {
                let ok = t.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.' | b'e' | b'E'));
                return if ok { t.parse().unwrap_or(f64::NAN) } else { f64::NAN };
            }
            let digits = &t[2..];
            if digits.is_empty() {
                return f64::NAN;
            }
            digits.chars().try_fold(0.0, |acc, c| c.to_digit(radix).map(|d| acc * f64::from(radix) + f64::from(d))).unwrap_or(f64::NAN)
        }
    }
}

pub const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[inline]
pub(super) fn modulo_u32(x: f64) -> u32 {
    #[expect(clippy::cast_possible_truncation, reason = "the comparison below confirms nothing was truncated")]
    let i = x as i32;
    if f64::from(i) == x {
        return i.cast_unsigned();
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "the comparison below confirms nothing was truncated")]
    let u = x as u32;
    if f64::from(u) == x {
        return u;
    }
    modulo_u32_slow(x)
}

#[cold]
#[inline(never)]
pub(super) fn modulo_u32_slow(x: f64) -> u32 {
    if !x.is_finite() {
        return 0;
    }
    let m = libm::trunc(x) % TWO_POW_32;
    let m = if m < 0.0 { m + TWO_POW_32 } else { m };
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "m is already reduced to [0, 2^32)")]
    let u = m as u32;
    u
}

pub fn number_text(x: f64) -> crate::SmallStr {
    let mut buf = [0u8; 20];
    if let Some(digits) = integer_digits(x, &mut buf) {
        return crate::SmallStr::from(core::str::from_utf8(digits).unwrap_or_default());
    }
    crate::SmallStr::from(ryu_js::Buffer::new().format(x))
}

pub(super) fn integer_digits(x: f64, buf: &mut [u8; 20]) -> Option<&[u8]> {
    #[expect(clippy::cast_possible_truncation, reason = "the comparison below confirms it is a safe integer")]
    let i = x as i64;
    #[expect(clippy::cast_precision_loss, reason = "exact within the safe integer range")]
    if x.abs() <= MAX_SAFE_INTEGER && i as f64 == x {
        let mut at = buf.len();
        let mut n = i.unsigned_abs();
        loop {
            at -= 1;
            let digit = (n % 10) as u8;
            buf[at] = b'0' + digit;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        if i < 0 {
            at -= 1;
            buf[at] = b'-';
        }
        return Some(&buf[at..]);
    }
    None
}

#[inline]
pub(super) fn to_int32(x: f64) -> i32 {
    modulo_u32(x).cast_signed()
}

pub(super) const MOD_INT_LIMIT: f64 = 4_611_686_018_427_387_904.0;

#[inline]
pub(super) fn remainder(a: f64, b: f64) -> f64 {
    if a.abs() <= MOD_INT_LIMIT && b.abs() <= MOD_INT_LIMIT && b != 0.0 {
        #[expect(clippy::cast_possible_truncation, reason = "magnitude at most 2^62, so the value fits in i64; the comparison below confirms it is an integer")]
        let (x, y) = (a as i64, b as i64);
        #[expect(clippy::cast_precision_loss, reason = "an integer whose magnitude is at most 2^62 is an exact f64")]
        if x as f64 == a && y as f64 == b {
            #[expect(clippy::cast_precision_loss, reason = "the remainder's magnitude is below the divisor's; exact")]
            let r = (x % y) as f64;
            return if r == 0.0 { 0.0f64.copysign(a) } else { r };
        }
    }
    fmod(a, b)
}

#[cold]
#[inline(never)]
pub(super) fn fmod(a: f64, b: f64) -> f64 {
    a % b
}

/// `a` to a whole power, rounded once: libm is one bit off for a tenth of the powers of ten.
fn whole_power(a: f64, b: f64) -> Option<f64> {
    const SPLIT: f64 = 134_217_729.0;
    let halves = |x: f64| {
        let t = SPLIT * x;
        let high = t - (t - x);
        (high, x - high)
    };
    // Products of two numbers and what each lacks to be exact
    let times = |(x, dx): (f64, f64), (y, dy): (f64, f64)| {
        let p = x * y;
        let ((xh, xl), (yh, yl)) = (halves(x), halves(y));
        let lacks = ((xh * yh - p) + xh * yl + xl * yh) + xl * yl + (x * dy + dx * y);
        let sum = p + lacks;
        (sum, lacks - (sum - p))
    };
    if libm::trunc(b) != b || b.abs() > 1024.0 || a == 0.0 || !a.is_finite() {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a whole number up to 1024")]
    let mut n = b.abs() as u32;
    let mut square = (a, 0.0);
    let mut power = (1.0, 0.0);
    while n != 0 {
        if n & 1 == 1 {
            power = times(power, square);
        }
        n >>= 1;
        if n != 0 {
            square = times(square, square);
        }
    }
    if b < 0.0 {
        let (p, dp) = power;
        let quotient = 1.0 / p;
        let (back, lacks) = times((quotient, 0.0), (p, 0.0));
        power = (quotient, quotient * ((1.0 - back) - lacks - quotient * dp));
    }
    let result = power.0 + power.1;
    // Where a part left the range of normal numbers, nothing is exact
    (result.is_normal() && result.abs() > 1e-290 && result.abs() < 1e299).then_some(result)
}

#[inline(never)]
pub(super) fn pow(a: f64, b: f64) -> f64 {
    if b.is_nan() || ((a == 1.0 || a == -1.0) && b.is_infinite()) {
        return f64::NAN;
    }
    whole_power(a, b).unwrap_or_else(|| libm::pow(a, b))
}

pub(super) fn index_of_number(x: f64) -> Option<u32> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "converted back and checked for equality")]
    let n = x as u32;
    (f64::from(n) == x && x <= MAX_INDEX).then_some(n)
}

/// The canonical text of an array index, kept on the stack: a keyed access with an integer key on an object
/// without an elements store looks the property up by this text instead of allocating a string for it.
pub(super) struct IndexText {
    digits: [u8; 10],
    start: usize,
}

impl IndexText {
    pub(super) fn new(mut i: u32) -> Self {
        let mut digits = [0u8; 10];
        let mut start = digits.len();
        loop {
            start -= 1;
            let d = (i % 10) as u8;
            digits[start] = b'0' + d;
            i /= 10;
            if i == 0 {
                break;
            }
        }
        Self { digits, start }
    }

    pub(super) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.digits[self.start..]).unwrap_or_default()
    }
}

pub(crate) fn index_of_str(s: &str) -> Option<u32> {
    let canonical = s == "0" || (!s.starts_with('0') && !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()));
    canonical.then(|| s.parse().ok()).flatten().filter(|&i| f64::from(i) <= MAX_INDEX)
}
