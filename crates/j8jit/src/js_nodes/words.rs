//! What is asked of values whatever they are: whether they are equal, and whether they are true.

use alloc::vec;

use j8framework::{Layout, ValueBits};
use jellygas::{Binary, Compare, Fs, Op, Rep, V};

use super::{Cursor, Expansion, Helper, Ops};
use crate::shared::{BIGINT_TAG, OBJECT_TAG, Reason, STRING_TAG, SYMBOL_TAG};

const _: () = assert!(ValueBits::UNDEFINED == ValueBits::BOXED_MIN && ValueBits::NULL == ValueBits::BOXED_MIN + (1 << ValueBits::TAG_SHIFT));
const _: () = assert!(OBJECT_TAG > SYMBOL_TAG && BIGINT_TAG > SYMBOL_TAG && STRING_TAG < SYMBOL_TAG && ValueBits::TRUE < STRING_TAG);

impl Ops {
    fn word_bits(c: Cursor, v: V) -> V {
        let v = Self::boxed(c, v);
        Self::raw(c, v)
    }

    /// Whether both are so.
    fn both(c: Cursor, a: V, b: V) -> V {
        let no = Self::bits(c, 0, Rep::Bool);
        c.push(Op::Select(a, b, no), Rep::Bool)
    }

    fn not_nan(c: Cursor, raw: V) -> V {
        Self::is(c, Compare::Ne, raw, ValueBits::CANONICAL_NAN)
    }

    /// Whether the numbers with the bits `a` and `b`, which are not the same, are 0 and -0.
    fn zeros(c: Cursor, a: V, b: V) -> V {
        let any = c.push(Op::Binary(Binary::Or, a, b), Rep::I64);
        let any = Self::with(c, Binary::Shl, any, 1);
        Self::is(c, Compare::Eq, any, 0)
    }

    fn units(c: Cursor, raw: V) -> V {
        let p = Self::untag(c, raw);
        Self::narrow(c, p, Layout::STR_UNITS, 4)
    }

    /// Whether it is `undefined` or `null`.
    fn nullish(c: Cursor, raw: V) -> V {
        let above = Self::with(c, Binary::Sub, raw, ValueBits::UNDEFINED);
        Self::is(c, Compare::LeU, above, ValueBits::NULL - ValueBits::UNDEFINED)
    }
}

impl Expansion {
    /// `Boolean(v)`.
    pub fn truthy(&mut self, c: Cursor, v: V) -> Option<V> {
        let raw = Ops::word_bits(c, v);
        let number = Ops::is_number(c, raw);
        c.choose(
            number,
            Rep::Bool,
            |c| {
                let (some, any) = (Ops::not_nan(c, raw), Ops::with(c, Binary::Shl, raw, 1));
                let any = Ops::is(c, Compare::Ne, any, 0);
                Some(Ops::both(c, some, any))
            },
            |c| {
                c.attempt(
                    Rep::Bool,
                    |c, miss| {
                        let string = Ops::has_tag(c, raw, STRING_TAG);
                        c.choose(
                            string,
                            Rep::Bool,
                            |c| {
                                let n = Ops::units(c, raw);
                                Some(Ops::is(c, Compare::Ne, n, 0))
                            },
                            |c| {
                                let big = Ops::has_tag(c, raw, BIGINT_TAG);
                                c.unless(big, false, miss);
                                let thing = Ops::bits(c, SYMBOL_TAG, Rep::I64);
                                let thing = c.push(Op::Compare(Compare::LeU, thing, raw), Rep::Bool);
                                let (yes, is_true) = (Ops::bits(c, 1, Rep::Bool), Ops::is(c, Compare::Eq, raw, ValueBits::TRUE));
                                Some(c.push(Op::Select(thing, yes, is_true), Rep::Bool))
                            },
                        )
                    },
                    |c| Some(self.call(c, Helper::ToBoolean, vec![raw])),
                )
            },
        )
    }

    /// `a === b`.
    pub fn same(&mut self, c: Cursor, a: V, b: V) -> Option<V> {
        let (a, b) = (Ops::word_bits(c, a), Ops::word_bits(c, b));
        let same = c.push(Op::Compare(Compare::Eq, a, b), Rep::Bool);
        c.choose(same, Rep::Bool, |c| Some(Ops::not_nan(c, a)), |c| self.alike(c, a, b, |c| Some(Ops::zeros(c, a, b))))
    }

    /// Whether the strings or `BigInt`s with the bits `a` and `b`, which are not the same, are equal; `others` tells it of what is not both of one of these.
    fn alike(&mut self, c: Cursor, a: V, b: V, others: impl FnOnce(Cursor) -> Option<V>) -> Option<V> {
        c.attempt(
            Rep::Bool,
            |c, miss| {
                let (x, y) = (Ops::has_tag(c, a, STRING_TAG), Ops::has_tag(c, b, STRING_TAG));
                let strings = Ops::both(c, x, y);
                c.choose(
                    strings,
                    Rep::Bool,
                    |c| {
                        let (n, m) = (Ops::units(c, a), Ops::units(c, b));
                        let long = c.push(Op::Compare(Compare::Eq, n, m), Rep::Bool);
                        c.unless(long, false, miss);
                        Some(Ops::bits(c, 0, Rep::Bool))
                    },
                    |c| {
                        let (x, y) = (Ops::has_tag(c, a, BIGINT_TAG), Ops::has_tag(c, b, BIGINT_TAG));
                        let big = Ops::both(c, x, y);
                        c.unless(big, false, miss);
                        others(c)
                    },
                )
            },
            |c| Some(self.call(c, Helper::StrictEquals, vec![a, b])),
        )
    }

    /// `a == b`; goes back when one is to be converted for it.
    pub fn equal(&mut self, c: Cursor, a: V, b: V, fs: Fs) -> Option<V> {
        let (a, b) = (Ops::word_bits(c, a), Ops::word_bits(c, b));
        let same = c.push(Op::Compare(Compare::Eq, a, b), Rep::Bool);
        c.choose(
            same,
            Rep::Bool,
            |c| Some(Ops::not_nan(c, a)),
            |c| {
                let (x, y) = (Ops::is_number(c, a), Ops::is_number(c, b));
                let numbers = Ops::both(c, x, y);
                c.choose(
                    numbers,
                    Rep::Bool,
                    |c| Some(Ops::zeros(c, a, b)),
                    |c| {
                        let (x, y) = (Ops::nullish(c, a), Ops::nullish(c, b));
                        let yes = Ops::bits(c, 1, Rep::Bool);
                        let any = c.push(Op::Select(x, yes, y), Rep::Bool);
                        c.choose(
                            any,
                            Rep::Bool,
                            |c| Some(Ops::both(c, x, y)),
                            |c| {
                                let (x, y) = (Ops::tag(c, a), Ops::tag(c, b));
                                let alike = c.push(Op::Compare(Compare::Eq, x, y), Rep::Bool);
                                Ops::check(c, alike, true, fs, Reason::Number);
                                self.alike(c, a, b, |c| Some(Ops::bits(c, 0, Rep::Bool)))
                            },
                        )
                    },
                )
            },
        )
    }
}
