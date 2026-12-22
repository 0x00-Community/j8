use alloc::string::String;
use alloc::vec::Vec;

use num_bigint::BigUint;
use num_traits::Euclid;

/// Digits of a BigInt, in halves: what takes long goes in steps, and the time grows slower than the square of the digits.
pub struct Digits {
    radix: u32,
    /// `radix` to the power `LEAF << i`.
    powers: Vec<BigUint>,
}

impl Digits {
    /// The digits that are read and written at once.
    const LEAF: usize = 1 << Self::LEAF_BITS;
    const LEAF_BITS: u32 = 8;

    /// With the powers for as long as `more` asks for the next, given the largest one and its exponent. `step` comes before each piece of work.
    fn new<E>(radix: u32, more: impl Fn(&BigUint, usize) -> bool, step: &impl Fn() -> Result<(), E>) -> Result<Self, E> {
        let mut powers = Vec::new();
        let (mut power, mut exponent) = (BigUint::from(radix).pow(1 << Self::LEAF_BITS), Self::LEAF);
        while more(&power, exponent) {
            step()?;
            let square = &power * &power;
            powers.push(core::mem::replace(&mut power, square));
            exponent *= 2;
        }
        Ok(Self { radix, powers })
    }

    /// `n` in `radix`, unless a `step` fails.
    pub fn write<E>(n: &BigUint, radix: u32, step: &impl Fn() -> Result<(), E>) -> Result<String, E> {
        // Those of a power of two are its bits
        if radix.is_power_of_two() {
            return Ok(n.to_str_radix(radix));
        }
        // The square of the last one is more than `n`
        let digits = Self::new(radix, |p, _| p <= n, step)?;
        let mut out = String::new();
        digits.append(n, digits.powers.len(), &mut out, step)?;
        Ok(out)
    }

    /// Appends `n`, which is below the power `k`: with zeros in front, unless it is the beginning.
    fn append<E>(&self, n: &BigUint, k: usize, out: &mut String, step: &impl Fn() -> Result<(), E>) -> Result<(), E> {
        let Some(k) = k.checked_sub(1) else {
            let text = n.to_str_radix(self.radix);
            if !out.is_empty() {
                out.extend(core::iter::repeat_n('0', Self::LEAF - text.len()));
            }
            out.push_str(&text);
            return Ok(());
        };
        step()?;
        let (high, low) = n.div_rem_euclid(&self.powers[k]);
        if !out.is_empty() || high != BigUint::ZERO {
            self.append(&high, k, out, step)?;
        }
        self.append(&low, k, out, step)
    }

    /// The number `digits` spell in `radix`; `None` when one of them is no digit.
    pub fn read(digits: &[u8], radix: u32) -> Option<BigUint> {
        if radix.is_power_of_two() {
            return BigUint::parse_bytes(digits, radix);
        }
        let Ok(powers) = Self::new(radix, |_, exponent| exponent < digits.len(), &|| Ok::<_, core::convert::Infallible>(()));
        powers.value(digits, powers.powers.len())
    }

    /// Of at most `LEAF << k` digits.
    fn value(&self, digits: &[u8], k: usize) -> Option<BigUint> {
        let Some(k) = k.checked_sub(1) else { return BigUint::parse_bytes(digits, self.radix) };
        match digits.len().checked_sub(Self::LEAF << k) {
            None | Some(0) => self.value(digits, k),
            Some(at) => Some(self.value(&digits[..at], k)? * &self.powers[k] + self.value(&digits[at..], k)?),
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/digits.rs"]
mod tests;
