use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::convert::Infallible;

use num_bigint::BigUint;

use super::Digits;

/// Numbers on both sides of where they are split, and some with nothing or everything set in between.
fn numbers(radix: u32) -> Vec<BigUint> {
    let one = BigUint::from(1u8);
    let around = |e: u32| {
        let p = BigUint::from(radix).pow(e);
        [&p - &one, p.clone(), p + &one]
    };
    let mut out: Vec<BigUint> = [1, 255, 256, 257, 511, 512, 513, 768, 1024, 3000].into_iter().flat_map(around).collect();
    out.extend([BigUint::ZERO, (&one << 9000u32) - &one, (&one << 9000u32) / 7u32]);
    out
}

#[test]
fn digits_are_those_of_the_number() {
    for radix in 2..=36 {
        for n in numbers(radix) {
            let text = n.to_str_radix(radix);
            assert_eq!(Digits::write(&n, radix, &|| Ok::<_, Infallible>(())), Ok(text.clone()), "radix {radix}");
            assert_eq!(Digits::read(text.as_bytes(), radix).as_ref(), Some(&n), "radix {radix}: {text}");
            assert_eq!(Digits::read(format!("{}{text}", "0".repeat(700)).as_bytes(), radix), Some(n), "radix {radix}: zeros and {text}");
        }
    }
}

#[test]
fn what_is_no_digit_is_refused_wherever_it_is() {
    for at in [0, 255, 256, 999] {
        let mut text = "1".repeat(1000).into_bytes();
        text[at] = b'a';
        assert_eq!(Digits::read(&text, 10), None, "at {at}");
        assert!(Digits::read(&text, 11).is_some(), "at {at}");
    }
}

#[test]
fn writing_ends_with_the_step_that_fails() {
    let n = BigUint::from(3u8).pow(20_000);
    let write = |most: usize| -> (Result<String, usize>, usize) {
        let taken = Cell::new(0);
        let r = Digits::write(&n, 10, &|| {
            taken.set(taken.get() + 1);
            if taken.get() > most { Err(most) } else { Ok(()) }
        });
        (r, taken.get())
    };
    let (whole, steps) = write(usize::MAX);
    assert!(whole.is_ok() && steps > 20, "{steps} steps");
    for most in [0, 1, steps / 2, steps - 1] {
        assert_eq!(write(most), (Err(most), most + 1));
    }
}
