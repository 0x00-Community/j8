//! Elements of typed arrays.

use j8framework::{ElementKind, Layout};
use jellygas::{Binary, Compare, Convert, Fs, Miss, Op, Rep, Unary, V};

use super::{Cursor, Else, Ops, element_access};
use crate::shared::Reason;

impl Ops {
    /// What the typed array at `p` has beside it; `fail` takes a condition and leaves unless it holds.
    fn view(c: Cursor, p: V, kind: ElementKind, fail: &mut dyn FnMut(Cursor, V)) -> V {
        let x = Self::load(c, p, Layout::OBJECT_CALL);
        let x = Self::untag(c, x);
        let some = Self::is(c, Compare::Ne, x, 0);
        fail(c, some);
        let tag = Self::narrow(c, x, 0, 1);
        let typed = Self::is(c, Compare::Eq, tag, Layout::FAST_TYPED_TAG.into());
        fail(c, typed);
        let have = Self::narrow(c, x, Layout::TYPED_KIND, 1);
        let right = Self::is(c, Compare::Eq, have, kind as u64);
        fail(c, right);
        x
    }

    /// Where the elements of the typed array with `x` beside it start, when all of them are in the buffer.
    fn bytes(c: Cursor, x: V, kind: ElementKind, write: bool, fail: &mut dyn FnMut(Cursor, V)) -> V {
        let window = Self::load(c, x, Layout::TYPED_WINDOW);
        let offset = Self::load(c, x, Layout::TYPED_OFFSET);
        let length = Self::load(c, x, Layout::TYPED_LENGTH);
        let size = Self::with(c, Binary::Shl, length, kind.size().trailing_zeros().into());
        let end = c.push(Op::Binary(Binary::Add, offset, size), Rep::I64);
        let room = Self::load(c, window, if write { Layout::WINDOW_ROOM } else { Layout::WINDOW_LEN });
        let fits = c.push(Op::Compare(Compare::LeU, end, room), Rep::Bool);
        fail(c, fits);
        let bytes = Self::load(c, window, Layout::WINDOW_BYTES);
        c.push(Op::Binary(Binary::Add, bytes, offset), Rep::I64)
    }

    pub(super) fn typed_bytes(c: Cursor, p: V, kind: ElementKind, write: bool, fs: Fs) -> V {
        let mut fail = |c: Cursor, holds: V| Self::check(c, holds, true, fs, Reason::Shape);
        let x = Self::view(c, p, kind, &mut fail);
        Self::bytes(c, x, kind, write, &mut fail)
    }

    pub(super) fn typed_count(c: Cursor, p: V, fs: Fs) -> V {
        let x = Self::callable(c, p, Layout::FAST_TYPED_TAG, Else::Back(fs, Reason::Shape));
        let tracks = Self::narrow(c, x, Layout::TYPED_TRACKS, 1);
        let fixed = Self::is(c, Compare::Eq, tracks, 0);
        Self::check(c, fixed, true, fs, Reason::Shape);
        let window = Self::load(c, x, Layout::TYPED_WINDOW);
        let offset = Self::load(c, x, Layout::TYPED_OFFSET);
        let length = Self::load(c, x, Layout::TYPED_LENGTH);
        let shift = Self::narrow(c, x, Layout::TYPED_SHIFT, 1);
        let shift = Self::convert(c, Convert::Bits, shift, Rep::I64);
        let size = c.push(Op::Binary(Binary::Shl, length, shift), Rep::I64);
        let end = c.push(Op::Binary(Binary::Add, offset, size), Rep::I64);
        let room = Self::load(c, window, Layout::WINDOW_LEN);
        let fits = c.push(Op::Compare(Compare::LeU, end, room), Rep::Bool);
        Self::check(c, fits, true, fs, Reason::Shape);
        let small = Self::is(c, Compare::LtU, length, 1 << 31);
        Self::check(c, small, true, fs, Reason::Shape);
        Self::narrow(c, x, Layout::TYPED_LENGTH, 4)
    }

    /// Only asked of a typed array.
    pub(super) fn typed_length(c: Cursor, p: V) -> V {
        let x = Self::load(c, p, Layout::OBJECT_CALL);
        let x = Self::untag(c, x);
        Self::load(c, x, Layout::TYPED_LENGTH)
    }

    /// The address of element `k` of `o`; `miss` when `o` is no typed array of the kind or has no such element.
    pub(super) fn typed_element(c: Cursor, o: V, k: V, kind: ElementKind, write: bool, miss: Miss) -> V {
        let mut fail = |c: Cursor, holds: V| c.unless(holds, true, miss);
        let p = Self::object_or(c, o, miss);
        let x = Self::view(c, p, kind, &mut fail);
        let i = Self::index_or(c, k, miss);
        let length = Self::load(c, x, Layout::TYPED_LENGTH);
        let there = c.push(Op::Compare(Compare::LtU, i, length), Rep::Bool);
        fail(c, there);
        let bytes = Self::bytes(c, x, kind, write, &mut fail);
        let off = Self::with(c, Binary::Shl, i, kind.size().trailing_zeros().into());
        c.push(Op::Binary(Binary::Add, bytes, off), Rep::I64)
    }
    /// The word of the element; `miss` also when it would be no Number.
    pub(super) fn typed_get(c: Cursor, o: V, k: V, kind: ElementKind, miss: Miss) -> V {
        let at = Self::typed_element(c, o, k, kind, false, miss);
        let load = |c: Cursor, rep: Rep| c.push(Op::Load(element_access(kind), at, 0), rep);
        let x = match kind {
            ElementKind::Float32 => {
                let x = load(c, Rep::F32);
                Self::convert(c, Convert::Float, x, Rep::F64)
            }
            ElementKind::Float64 => load(c, Rep::F64),
            ElementKind::Uint32 => {
                let x = load(c, Rep::I32);
                Self::convert(c, Convert::UintToFloat, x, Rep::F64)
            }
            _ => load(c, Rep::I32),
        };
        Self::boxed(c, x)
    }

    /// Stores the Number `x` as element `k` of `o`; `miss` when `x` is none or too large to take its low bits here.
    pub(super) fn typed_set(c: Cursor, [o, k, x]: [V; 3], kind: ElementKind, miss: Miss) {
        let float = |c: Cursor| match c.graph().inst(x).rep {
            Rep::F64 => x,
            Rep::I32 => Self::convert(c, Convert::IntToFloat, x, Rep::F64),
            _ => {
                let w = Self::boxed(c, x);
                let raw = Self::raw(c, w);
                let number = Self::is_number(c, raw);
                c.unless(number, true, miss);
                Self::convert(c, Convert::Bits, raw, Rep::F64)
            }
        };
        let x = match kind {
            ElementKind::Float64 => float(c),
            ElementKind::Float32 => {
                let f = float(c);
                Self::convert(c, Convert::Float, f, Rep::F32)
            }
            ElementKind::Uint8Clamped => {
                let f = float(c);
                Self::clamped(c, f)
            }
            _ if c.graph().inst(x).rep == Rep::I32 => x,
            _ => {
                let f = float(c);
                let (i, fits) = Self::low_int(c, f);
                c.unless(fits, true, miss);
                i
            }
        };
        let at = Self::typed_element(c, o, k, kind, true, miss);
        c.push(Op::Store(element_access(kind), at, 0, x), Rep::None);
    }

    /// The float as a byte: one between two integers as the nearer, halves as the even one, and what is no number as 0.
    fn clamped(c: Cursor, f: V) -> V {
        let f = c.push(Op::Unary(Unary::Nearest, f), Rep::F64);
        let i = Self::convert(c, Convert::FloatToInt, f, Rep::I32);
        let (none, all) = (Self::bits(c, 0, Rep::I32), Self::bits(c, 255, Rep::I32));
        let i = c.push(Op::Binary(Binary::Max, i, none), Rep::I32);
        c.push(Op::Binary(Binary::Min, i, all), Rep::I32)
    }
}
