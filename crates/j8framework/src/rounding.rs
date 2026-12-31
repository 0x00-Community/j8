//! Rounding to whole numbers. `libm` has these in software where the baseline of the architecture has no instruction for them, as
//! x86-64; the conversions to an integer and back that they are here are instructions everywhere.

/// From here on every number is whole
const WHOLE: f64 = 4_503_599_627_370_496.0;

/// Toward zero; what is not finite stays as it is, and so does the sign of zero
#[inline]
pub fn trunc(x: f64) -> f64 {
    // (also false for NaN)
    if x.abs() < WHOLE { whole(x).copysign(x) } else { x }
}

#[inline]
pub fn floor(x: f64) -> f64 {
    let t = trunc(x);
    if t > x { t - 1.0 } else { t }
}

#[inline]
pub fn ceil(x: f64) -> f64 {
    let t = trunc(x);
    if t < x { t + 1.0 } else { t }
}

#[inline]
#[expect(clippy::cast_precision_loss, reason = "the caller checked that it is below 2^52")]
fn whole(x: f64) -> f64 {
    // SAFETY: below 2^52, and no NaN
    unsafe { x.to_int_unchecked::<i64>() as f64 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn they_agree_with_libm() {
        let mut bits = 0x9e37_79b9_7f4a_7c15u64;
        let random = core::iter::repeat_with(|| {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            f64::from_bits(bits)
        });
        let small = (-4000..4000).map(|n| f64::from(n) / 8.0);
        let edges = [0.0, -0.0, 0.499_999_999_999_999_94, f64::MAX, f64::MIN_POSITIVE, f64::INFINITY, f64::NAN, super::WHOLE - 0.5, super::WHOLE + 1.0];
        for x in random.take(200_000).chain(small).chain(edges).flat_map(|x| [x, -x]) {
            assert_eq!(super::trunc(x).to_bits(), libm::trunc(x).to_bits(), "trunc {x:e}");
            assert_eq!(super::floor(x).to_bits(), libm::floor(x).to_bits(), "floor {x:e}");
            assert_eq!(super::ceil(x).to_bits(), libm::ceil(x).to_bits(), "ceil {x:e}");
        }
    }
}
