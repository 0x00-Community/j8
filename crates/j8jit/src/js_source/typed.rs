//! Elements of typed arrays.

use j8executor::Elements;
use j8framework::ElementKind;
use jellygas::{Binary, Compare, Convert, Op, Rep, Unary, V};

use super::{At, Fact, HINT_FLOAT, JsSource};
use crate::js_nodes::{JsNode, element_access};
use crate::shared::Reason;

impl<'e, 'p> JsSource<'e, 'p> {
    /// The kind of the typed arrays the keyed access was of, all of one kind, when machine code can go by it here.
    fn typed_kind(&self, h: &At<'_, 'e, 'p>, o: V) -> Option<ElementKind> {
        if self.is_generic(h) || Self::is_virtual(h, o) || !matches!(Self::rep(h, o), Rep::Word | Rep::I64) {
            return None;
        }
        self.typed_seen(h.pc())
    }

    /// The same by what was seen alone.
    pub(super) fn typed_seen(&self, pc: u32) -> Option<ElementKind> {
        let only = self.f.elements(pc as usize) == Elements::TYPED;
        self.f.element_kind(pc as usize).filter(|k| only && !matches!(k, ElementKind::Float16 | ElementKind::BigInt64 | ElementKind::BigUint64))
    }

    /// The address of element `k` of `o`, a typed array of the kind that has one there.
    fn typed_element(&self, h: &mut At<'_, 'e, 'p>, o: V, k: V, kind: ElementKind, write: bool) -> Option<V> {
        let i = self.index(h, k)?;
        let p = Self::object(h, o);
        let fs = h.state();
        let bytes = Self::js(h, JsNode::TypedBytes(p, kind, write, fs), Rep::I64);
        let length = Self::js(h, JsNode::TypedLength(p, bytes), Rep::I64);
        // A negative one is past every length
        let i = h.push(Op::Convert(Convert::Bits, i), Rep::I64);
        let there = Self::is(h, Compare::LtU, i, length);
        Self::check(h, there, true, fs, Reason::Shape);
        let shift = h.push(Op::Bits(kind.size().trailing_zeros().into()), Rep::I64);
        let off = Self::binary(h, Binary::Shl, i, shift);
        Some(Self::binary(h, Binary::Add, bytes, off))
    }

    /// `k` as an index; goes back for good when it is none.
    fn index(&self, h: &mut At<'_, 'e, 'p>, k: V) -> Option<V> {
        if Self::rep(h, k) == Rep::I32 || self.hint(h.pc()) & HINT_FLOAT == 0 {
            return self.as_int(h, k);
        }
        // Here the hint is about the element
        let f = self.as_float(h, k)?;
        let i = h.push(Op::Convert(Convert::FloatToInt, f), Rep::I32);
        let back = Self::float(h, i);
        let exact = Self::is(h, Compare::Eq, back, f);
        let fs = h.state();
        Self::check(h, exact, true, fs, Reason::Shape);
        Some(i)
    }

    /// `o[k]` as far as only typed arrays of one kind were seen there.
    pub(super) fn get_typed(&self, h: &mut At<'_, 'e, 'p>, o: V, k: V) -> Option<V> {
        let kind = self.typed_kind(h, o)?;
        let at = self.typed_element(h, o, k, kind, false)?;
        let access = element_access(kind);
        Some(match kind {
            ElementKind::Float32 => {
                let x = h.push(Op::Load(access, at, 0), Rep::F32);
                h.push(Op::Convert(Convert::Float, x), Rep::F64)
            }
            ElementKind::Float64 => h.push(Op::Load(access, at, 0), Rep::F64),
            ElementKind::Uint32 => {
                let x = h.push(Op::Load(access, at, 0), Rep::I32);
                if self.hint(h.pc()) & HINT_FLOAT != 0 {
                    return Some(h.push(Op::Convert(Convert::UintToFloat, x), Rep::F64));
                }
                Self::not_negative(h, x);
                h.learn(Fact::NotNegative(x));
                x
            }
            _ => {
                let x = h.push(Op::Load(access, at, 0), Rep::I32);
                if matches!(kind, ElementKind::Uint8 | ElementKind::Uint8Clamped | ElementKind::Uint16) {
                    h.learn(Fact::NotNegative(x));
                }
                x
            }
        })
    }

    /// `o[k] = v` likewise; whether it is done.
    pub(super) fn set_typed(&self, h: &mut At<'_, 'e, 'p>, o: V, k: V, v: V) -> bool {
        let Some(kind) = self.typed_kind(h, o) else { return false };
        if !matches!(Self::rep(h, v), Rep::I32 | Rep::F64 | Rep::Word) || Self::is_virtual(h, v) {
            return false;
        }
        let Some(v) = self.to_element(h, kind, v) else { return false };
        let Some(at) = self.typed_element(h, o, k, kind, true) else { return false };
        h.push(Op::Store(element_access(kind), at, 0, v), Rep::None);
        true
    }

    /// The number as the elements are, of which the low bytes are stored.
    fn to_element(&self, h: &mut At<'_, 'e, 'p>, kind: ElementKind, v: V) -> Option<V> {
        match kind {
            ElementKind::Float32 => {
                let f = self.as_float(h, v)?;
                Some(h.push(Op::Convert(Convert::Float, f), Rep::F32))
            }
            ElementKind::Float64 => self.as_float(h, v),
            ElementKind::Uint8Clamped => {
                let i = if Self::rep(h, v) == Rep::I32 {
                    v
                } else {
                    // Halves go to the even one, and what is no number to 0
                    let f = self.as_float(h, v)?;
                    let f = h.push(Op::Unary(Unary::Nearest, f), Rep::F64);
                    h.push(Op::Convert(Convert::FloatToInt, f), Rep::I32)
                };
                let (none, all) = (Self::int(h, 0), Self::int(h, 255));
                let i = Self::binary(h, Binary::Max, i, none);
                Some(Self::binary(h, Binary::Min, i, all))
            }
            _ => self.as_low_int(h, v),
        }
    }
}
