//! Accessors: a getter or a setter that an access was seen to call is called as any other function.

use j8executor::PropertyFeedback;
use j8framework::FastInline;
use jellygas::{Flow as Gas, Op, Rep, V};

use super::{At, Flow, HINT_GENERIC, JsSource, R};
use crate::js_nodes::{Helper, JsNode, Made};
use crate::shared::Shared;

impl<'e, 'p> JsSource<'e, 'p> {
    /// The read of a property of `obj` that calls a getter, for `dest`. `None` when none was seen, or the runtime is to call it.
    pub(super) fn get_accessor(&self, h: &mut At<'_, 'e, 'p>, obj: V, dest: usize) -> R<Option<Flow<'e, 'p>>> {
        let Some(fb) = self.accessor_seen(h) else { return Ok(None) };
        let Some(seen) = fb.called else { return Ok(None) };
        if let Some(tf) = self.target(seen) {
            let Some(getter) = self.accessor(h, obj, &fb, false) else { return Ok(None) };
            self.u.seen.borrow_mut().codes.push(tf.id());
            return self.call_known(h, tf, vec![getter, obj], dest);
        }
        let Some(d) = self.direct(seen, 0) else { return Ok(None) };
        let Some(getter) = self.accessor(h, obj, &fb, false) else { return Ok(None) };
        let fs = h.state();
        Self::js(h, JsNode::CheckNative(getter, d.native, fs), Rep::None);
        let v = if d.inline == Some(FastInline::TypedLength) && fb.typed {
            let p = Self::object(h, obj);
            let n = Self::js(h, JsNode::TypedCount(p, fs), Rep::I32);
            h.learn(super::Fact::NotNegative(n));
            n
        } else {
            Self::helper(h, Helper::Direct(d.index, d.out), &[getter, obj])?
        };
        h.set(dest, v);
        Ok(Some(Gas::Next))
    }

    /// The store of `v` in a property of `obj` that calls a setter; `None` as for [`Self::get_accessor`].
    pub(super) fn set_accessor(&self, h: &mut At<'_, 'e, 'p>, obj: V, v: V) -> R<Option<Flow<'e, 'p>>> {
        let Some(fb) = self.accessor_seen(h) else { return Ok(None) };
        let Some(tf) = fb.called.and_then(|seen| self.target(seen)) else { return Ok(None) };
        let Some(setter) = self.accessor(h, obj, &fb, true) else { return Ok(None) };
        self.u.seen.borrow_mut().codes.push(tf.id());
        self.call_known(h, tf, vec![setter, obj, v], self.nowhere())
    }

    /// The load of a global that the global object has a getter for, for `dest`; `None` as for [`Self::get_accessor`].
    pub(super) fn global_accessor(&self, h: &mut At<'_, 'e, 'p>, dest: usize) -> R<Option<Flow<'e, 'p>>> {
        let Some(fb) = self.f.global(h.pc() as usize).filter(|fb| !self.is_generic(h) && fb.scope == self.u.realm.scope && fb.global == self.u.realm.global) else {
            return Ok(None);
        };
        let Some(tf) = fb.getter.and_then(|seen| self.target(seen)) else { return Ok(None) };
        let fs = h.state();
        let Some((base, at, access)) = self.global_property(h, &fb, fs) else { return Ok(None) };
        let word = h.push(Op::Load(access, base, at), Rep::Word);
        let getter = Self::js(h, JsNode::Accessor(word, false, fs), Rep::I64);
        let global = self.realm(h, Shared::GLOBAL);
        self.u.seen.borrow_mut().codes.push(tf.id());
        self.call_known(h, tf, vec![getter, global], dest)
    }

    fn accessor_seen(&self, h: &At<'_, 'e, 'p>) -> Option<PropertyFeedback> {
        let pc = h.pc();
        if self.hint(pc) & HINT_GENERIC != 0 || self.f.string_property(pc as usize).is_some() {
            return None;
        }
        self.f.property(pc as usize).filter(|fb| fb.called.is_some() && (fb.shape.is_some() || fb.depth >= 1) && self.is_placed(fb))
    }

    /// The address of the function that `obj` has, or its prototypes, as `fb` tells.
    fn accessor(&self, h: &mut At<'_, 'e, 'p>, obj: V, fb: &PropertyFeedback, set: bool) -> Option<V> {
        let (holder, shape) = match h.object(obj) {
            Some((&Made::Shape(shape), fields)) => {
                let proto = fields[0];
                if fb.depth == 0 || fb.typed || shape != fb.shape {
                    return None;
                }
                (self.holder(h, proto, fb), fb.chain.last().copied())
            }
            Some(_) => return None,
            None => {
                let p = Self::object(h, obj);
                self.check_shape_of(h, p, fb.shape, fb.typed);
                if fb.depth == 0 {
                    (p, fb.shape)
                } else {
                    let proto = self.first_proto(h, p, fb);
                    (self.holder(h, proto, fb), fb.chain.last().copied())
                }
            }
        };
        let word = self.slot_of(h, holder, fb.slot, shape);
        let fs = h.state();
        Some(Self::js(h, JsNode::Accessor(word, set, fs), Rep::I64))
    }
}
