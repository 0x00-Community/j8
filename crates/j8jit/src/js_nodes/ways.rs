//! Loads of a property from objects of several shapes, each of which has it elsewhere.

use alloc::vec::Vec;

use j8framework::{Layout, ShapeKey, StorePath, Value, ValueBits};
use jellygas::{Access, Compare, Convert, Op, Rep, V};

use super::{Cursor, Else, Ops, PROPERTIES};
use crate::shared::{OBJECT_TAG, STRING_TAG};

/// Where a cell of a property is.
#[derive(Clone, Debug)]
pub enum Spot {
    /// At an offset in the object.
    Inline(usize),
    /// At an offset in the one leaf of its store.
    Leaf(usize),
    /// At the end of a path in its store.
    Stored(StorePath),
}

/// Where the objects of a shape have the property.
#[derive(Clone, Debug)]
pub struct Way {
    pub shape: Option<ShapeKey>,
    /// They are typed arrays.
    pub typed: bool,
    /// The prototypes up to the one that has it, or all there are when none has.
    pub chain: Vec<ShapeKey>,
    pub spot: Option<Spot>,
}

/// The ways to a property: by the shapes of objects, and of arrays and of strings that it is the length.
#[derive(Clone, Debug)]
pub struct Ways {
    pub shapes: Vec<Way>,
    pub arrays: bool,
    pub strings: bool,
    /// What is found may have to be made first.
    pub lazy: bool,
}

impl Ops {
    /// The property of `v` that the ways lead to.
    pub fn found(c: Cursor, v: V, ways: &Ways, or: Else) -> V {
        if c.graph().inst(v).rep == Rep::I64 {
            return Self::found_in(c, v, ways, or);
        }
        let raw = Self::received(c, v);
        let object = |c: Cursor| {
            let object = Self::has_tag(c, raw, OBJECT_TAG);
            or.unless(c, object, true);
            let p = Self::untag(c, raw);
            Self::found_in(c, p, ways, or)
        };
        if !ways.strings {
            return object(c);
        }
        let string = Self::has_tag(c, raw, STRING_TAG);
        let length = |c: Cursor| {
            let p = Self::untag(c, raw);
            let n = Self::narrow(c, p, Layout::STR_UNITS, 4);
            Self::number(c, n)
        };
        if ways.shapes.is_empty() && !ways.arrays {
            or.unless(c, string, true);
            return length(c);
        }
        c.choose(string, Rep::Word, |c| Some(length(c)), |c| Some(object(c))).expect("a value")
    }

    /// The word of a number of 32 bits without a sign.
    fn number(c: Cursor, n: V) -> V {
        let n = Self::convert(c, Convert::UintToFloat, n, Rep::F64);
        Self::convert(c, Convert::Bits, n, Rep::Word)
    }

    /// How many elements the array at `p` has, without a sign.
    pub fn array_length(c: Cursor, p: V, or: Else) -> V {
        let sparse = Self::has_bit(c, p, Layout::OBJECT_FLAGS, Layout::OBJECT_SPARSE_BIT);
        or.unless(c, sparse, false);
        Self::narrow(c, p, Layout::ARRAY_LEN, 4)
    }

    fn found_in(c: Cursor, p: V, ways: &Ways, or: Else) -> V {
        if !ways.arrays {
            return Self::by_shape(c, p, &ways.shapes, ways.lazy, or);
        }
        let array = Self::has_bit(c, p, Layout::OBJECT_CLASS, Layout::OBJECT_ARRAY_BIT);
        let length = |c: Cursor| {
            let n = Self::array_length(c, p, or);
            Self::number(c, n)
        };
        if ways.shapes.is_empty() {
            or.unless(c, array, true);
            return length(c);
        }
        c.choose(array, Rep::Word, |c| Some(length(c)), |c| Some(Self::by_shape(c, p, &ways.shapes, ways.lazy, or))).expect("a value")
    }

    fn by_shape(c: Cursor, p: V, ways: &[Way], lazy: bool, or: Else) -> V {
        let (way, more) = ways.split_first().expect("a way");
        let right = Self::has_shape(c, p, way.shape);
        if more.is_empty() {
            or.unless(c, right, true);
            return Self::along(c, p, way, lazy, or);
        }
        c.choose(right, Rep::Word, |c| Some(Self::along(c, p, way, lazy, or)), |c| Some(Self::by_shape(c, p, more, lazy, or))).expect("a value")
    }

    /// The property of the object at `p`, which has the shape of the way.
    fn along(c: Cursor, p: V, way: &Way, lazy: bool, or: Else) -> V {
        Self::of_shape(c, p, way.shape, way.typed, or);
        let mut p = p;
        for &shape in &way.chain {
            p = Self::proto(c, p);
            let some = Self::is(c, Compare::Ne, p, 0);
            or.unless(c, some, true);
            Self::check_shape(c, p, Some(shape), false, or);
        }
        let Some(spot) = &way.spot else {
            let end = Self::proto(c, p);
            let none = Self::is(c, Compare::Eq, end, 0);
            or.unless(c, none, true);
            return Self::bits(c, ValueBits::UNDEFINED, Rep::Word);
        };
        let (base, off) = match spot {
            Spot::Inline(off) => (p, *off),
            Spot::Leaf(off) => (Self::store_of(c, p), *off),
            Spot::Stored(path) => {
                let store = Self::store_of(c, p);
                let head = Self::load(c, store, 0);
                let same = Self::is(c, Compare::Eq, head, path.head as u64);
                or.unless(c, same, true);
                let leaf = path.kids.iter().fold(store, |p, &kid| {
                    let w = Self::load(c, p, kid);
                    Self::untag(c, w)
                });
                (leaf, path.cell)
            }
        };
        let v = c.push(Op::Load(Access { memory: PROPERTIES, ..Access::WORD }, base, i32::try_from(off).expect("a field")), Rep::Word);
        if lazy {
            let raw = Self::raw(c, v);
            let tag = Self::tag(c, raw);
            let lazy = Self::is(c, Compare::Eq, tag, Value::LAZY_TAG);
            or.unless(c, lazy, false);
        }
        v
    }

    fn proto(c: Cursor, p: V) -> V {
        let w = Self::load(c, p, Layout::OBJECT_PROTO);
        Self::untag(c, w)
    }

    fn store_of(c: Cursor, p: V) -> V {
        let w = Self::load(c, p, Layout::OBJECT_STORE);
        Self::untag(c, w)
    }
}
