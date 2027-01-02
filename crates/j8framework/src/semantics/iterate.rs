//! Iterators (ECMA-262 7.4) and lists.

use super::errors::ErrorKind;
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Error, IterKind, IteratorState, JsObject, Key, ObjectData, ObjectKind, PropertyKey, Scope, Slot, Value};
use alloc::format;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, crate::Collect)]
#[collect(no_drop)]
pub struct IterRecord<'scope> {
    pub iterator: Value<'scope>,
    pub next: Value<'scope>,
}

impl<'scope> Scope<'scope, '_> {
    pub fn list_from_array_like(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        if v.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "CreateListFromArrayLike called on non-object"));
        }
        let len = self.length_of_array_like(v)?;
        let mut out = Vec::new();
        let mut i = 0.0;
        while i < len {
            out.push(self.get_index(v, i)?);
            i += 1.0;
        }
        Ok(out)
    }

    /// [`Self::get_iterator`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn get_iterator_safe(&mut self, v: Value<'scope>) -> Result<IterRecord<'scope>, Error> {
        let iterator = self.iterator_object_in(v, true)?;
        let next = self.get_named(iterator, "next")?;
        Ok(IterRecord { iterator, next })
    }

    pub fn get_iterator(&mut self, v: Value<'scope>) -> Result<IterRecord<'scope>, Error> {
        let iterator = self.iterator_object(v)?;
        let next = self.get_named(iterator, "next")?;
        Ok(IterRecord { iterator, next })
    }

    /// `CreateAsyncFromSyncIterator` (ECMA-262 27.1.6.1)
    pub fn async_from_sync_iterator(&mut self, sync: IterRecord<'scope>) -> Result<IterRecord<'scope>, Error> {
        let iterator = ObjectData { kind: ObjectKind::AsyncFromSyncIterator(sync), proto: Some(self.context.async_from_sync_iterator_proto), ..ObjectData::default() }.alloc(self.mc);
        let next = self.get_named(iterator.into(), "next")?;
        Ok(IterRecord { iterator: iterator.into(), next })
    }

    pub fn iterator_object(&mut self, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.iterator_object_in(v, false)
    }

    /// [`Self::iterator_object`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn iterator_object_safe(&mut self, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.iterator_object_in(v, true)
    }

    fn iterator_object_in(&mut self, v: Value<'scope>, safe: bool) -> Result<Value<'scope>, Error> {
        self.iterator_or(v, safe, |a, v| {
            let invoke = a.invoke;
            invoke.iterated(a, v).map_or_else(|| a.not_iterable(v), |message| a.throw(ErrorKind::Type, &message))
        })
    }

    fn iterator_or(&mut self, v: Value<'scope>, safe: bool, failure: impl FnOnce(&Self, Value<'scope>) -> Error) -> Result<Value<'scope>, Error> {
        let method = if v.is_nullish() { Value::Undefined } else { self.get_symbol(v, self.context.symbols.iterator, v)? };
        if !self.is_callable(method) {
            return Err(failure(self, v));
        }
        let iterator = self.call_in(method, v, &[], safe)?;
        if iterator.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "Result of the Symbol.iterator method is not an object"));
        }
        Ok(iterator)
    }

    pub fn array_iter_step(&mut self, o: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let ObjectKind::Iterator(IteratorState::Array { target, index, kind }) = o.borrow().kind else {
            return Err(self.throw(ErrorKind::Type, "next method called on an incompatible receiver"));
        };
        let Some(target) = target else { return Ok(None) };
        let r = self.array_iter_item(o, target, f64::from(u32::try_from(index).unwrap_or(u32::MAX)), kind);
        // An error ends it as the last element does
        if !matches!(r, Ok(Some(_)))
            && let ObjectKind::Iterator(IteratorState::Array { target, .. }) = &mut o.borrow_mut(self.mc).kind
        {
            *target = None;
        }
        r
    }

    fn array_iter_item(&mut self, o: JsObject<'scope>, target: Value<'scope>, i: f64, kind: IterKind) -> Result<Option<Value<'scope>>, Error> {
        let len = match target.as_object().filter(|o| !o.is_array()).and_then(Self::typed_array) {
            #[expect(clippy::cast_precision_loss, reason = "the element count is far below 2^53")]
            Some((k, view)) => match Self::view_length(&view, k.size()) {
                Some(n) => n as f64,
                None => return Err(self.throw(ErrorKind::Type, "Cannot iterate over a detached or out-of-bounds TypedArray")),
            },
            None => self.length_of_array_like(target)?,
        };
        if i >= len {
            return Ok(None);
        }
        if let ObjectKind::Iterator(IteratorState::Array { index, .. }) = &mut o.borrow_mut(self.mc).kind {
            *index += 1;
        }
        Ok(Some(match kind {
            IterKind::Keys => i.into(),
            IterKind::Values => self.get_keyed(target, i.into())?,
            IterKind::Entries => {
                let v = self.get_keyed(target, i.into())?;
                self.array(alloc::vec![i.into(), v]).into()
            }
        }))
    }

    pub fn string_iter_step(&mut self, o: JsObject<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let ObjectKind::Iterator(IteratorState::String { s, pos }) = o.borrow().kind else {
            return Err(self.throw(ErrorKind::Type, "next method called on an incompatible receiver"));
        };
        if let Some(w) = s.wide().filter(|_| s.lone_surrogates()) {
            let Some(&first) = w.get(pos) else { return Ok(None) };
            let pair = (0xD800..0xDC00).contains(&first) && w.get(pos + 1).is_some_and(|u| (0xDC00..0xE000).contains(u));
            let n = if pair { 2 } else { 1 };
            if let ObjectKind::Iterator(IteratorState::String { pos, .. }) = &mut o.borrow_mut(self.mc).kind {
                *pos += n;
            }
            return Ok(Some(self.string_units(&w[pos..pos + n]).into()));
        }
        let Some(c) = s[pos..].chars().next() else { return Ok(None) };
        if let ObjectKind::Iterator(IteratorState::String { pos, .. }) = &mut o.borrow_mut(self.mc).kind {
            *pos += c.len_utf8();
        }
        Ok(Some(if c.is_ascii() { self.unit_string(u16::from(c as u8)) } else { self.string(c.encode_utf8(&mut [0; 4])) }.into()))
    }

    pub fn iterator_step(&mut self, it: IterRecord<'scope>) -> Result<Option<Value<'scope>>, Error> {
        self.iterator_step_in(it, false)
    }

    /// [`Self::iterator_step`] of the iterator held at `at` with its `next` after it, which can be collected in: `held` is kept right.
    pub fn iterator_step_held(&mut self, held: &mut [Value<'scope>], at: usize) -> Result<Option<Value<'scope>>, Error> {
        let it = IterRecord { iterator: held[at], next: held[at + 1] };
        if let Some(r) = self.builtin_step(it) {
            return r;
        }
        self.keeping(held, |a| a.iterator_step_in(it, true))
    }

    /// What the iterator `method` makes of `v` gives until it is done, which can be collected in: `held` is kept right.
    pub fn listed_by(&mut self, held: &mut [Value<'scope>], method: Value<'scope>, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        self.keeping(held, |a| {
            if !a.is_callable(method) {
                return Err(a.throw(ErrorKind::Type, "Symbol.iterator is not a function"));
            }
            let iterator = a.call_safe(method, v, &[])?;
            if iterator.as_object().is_none() {
                return Err(a.throw(ErrorKind::Type, "Result of the Symbol.iterator method is not an object"));
            }
            let next = a.get_named(iterator, "next")?;
            a.listed(IterRecord { iterator, next })
        })
    }

    /// What an iterator gives until it is done. The caller uses nothing it had once this returns: values may have moved.
    pub fn listed(&mut self, it: IterRecord<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        let at = self.handles.len();
        self.handles.extend([it.iterator, it.next]);
        let r = loop {
            let it = IterRecord { iterator: self.handles[at], next: self.handles[at + 1] };
            match self.iterator_step_in(it, true) {
                Ok(Some(v)) => self.handles.push(v),
                Ok(None) => break Ok(self.handles.split_off(at + 2)),
                Err(e) => break Err(e),
            }
        };
        self.handles.truncate(at);
        r
    }

    /// The step of an iterator over an array or a text whose `next` is the engine's own.
    #[inline]
    fn builtin_step(&mut self, it: IterRecord<'scope>) -> Option<Result<Option<Value<'scope>>, Error>> {
        if let (ValueKind::Object(n), ValueKind::Object(o)) = (it.next.kind(), it.iterator.kind()) {
            let [array, string, _] = *self.context.builtin_nexts.get();
            let (is_array, is_string) = match &o.borrow().kind {
                ObjectKind::Iterator(IteratorState::Array { .. }) => (true, false),
                ObjectKind::Iterator(IteratorState::String { .. }) => (false, true),
                _ => (false, false),
            };
            let builtin = if is_array {
                array
            } else if is_string {
                string
            } else {
                None
            };
            if builtin.is_some_and(|k| ScopeLocal::ptr_eq(k, n)) {
                return Some(if is_array { self.array_iter_step(o) } else { self.string_iter_step(o) });
            }
        }
        None
    }

    fn iterator_step_in(&mut self, it: IterRecord<'scope>, safe: bool) -> Result<Option<Value<'scope>>, Error> {
        if let Some(r) = self.builtin_step(it) {
            return r;
        }
        let r = self.call_in(it.next, it.iterator, &[], safe)?;
        if r.as_object().is_none() {
            let what = self.to_string(r)?;
            return Err(self.throw(ErrorKind::Type, &format!("Iterator result {} is not an object", &**what)));
        }
        let done = self.get_named(r, "done")?;
        if self.to_boolean(done) { Ok(None) } else { Ok(Some(self.get_named(r, "value")?)) }
    }

    pub fn iterator_close(&mut self, iterator: Value<'scope>) -> Result<(), Error> {
        let ret = self.get_named(iterator, "return")?;
        if ret.is_nullish() {
            return Ok(());
        }
        let r = self.call(ret, iterator, &[])?;
        if r.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "Iterator result is not an object"));
        }
        Ok(())
    }

    pub fn iterator_close_abrupt(&mut self, iterator: Value<'scope>, e: Error) -> Error {
        if matches!(e, Error::Terminated) {
            return e;
        }
        let saved = self.mc.take_exception();
        let _ = self.iterator_close(iterator);
        self.mc.take_exception();
        if let Some(v) = saved {
            self.mc.raise(v);
        }
        e
    }

    pub fn iter_result(&self, value: Value<'scope>, done: bool) -> JsObject<'scope> {
        let o = self.object_with(2);
        o.fill(self.mc, self.context.iter_result, [Slot::Data(value), Slot::Data(done.into())]);
        o
    }

    pub fn builtin_iterator(&self, state: IteratorState<'scope>) -> JsObject<'scope> {
        let proto = match state {
            IteratorState::Array { .. } => self.context.array_iterator_proto,
            IteratorState::String { .. } => self.context.string_iterator_proto,
        };
        ObjectData { kind: ObjectKind::Iterator(state), proto: Some(proto), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn array_iterator(&self, target: Value<'scope>, kind: IterKind) -> JsObject<'scope> {
        self.builtin_iterator(IteratorState::Array { target: Some(target), index: 0, kind })
    }

    /// Whether going through an array that has no iterator of its own gives its elements, as no script has changed how that is done.
    pub fn iterates_arrays(&mut self) -> Result<bool, Error> {
        let [next, _, values] = *self.context.builtin_nexts.get();
        let (array, iterator) = (self.context.array_proto, self.context.array_iterator_proto);
        let found = [(iterator, Key::Str("next"), next), (array, Key::Sym(self.context.symbols.iterator), values)];
        for (o, key, want) in found {
            let has = self.get_own_property(o, key)?.and_then(|p| p.value()).and_then(Value::as_object);
            if !matches!((has, want), (Some(a), Some(b)) if ScopeLocal::ptr_eq(a, b)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether it is an array that going through gives the elements of.
    pub fn iterates_as_array(&mut self, v: Value<'scope>) -> Result<bool, Error> {
        let Some(o) = v.as_object().filter(|o| o.is_array()) else { return Ok(false) };
        let plain = o.proto().is_some_and(|p| ScopeLocal::ptr_eq(p, self.context.array_proto));
        Ok(plain && self.get_own_property(o, Key::Sym(self.context.symbols.iterator))?.is_none() && self.iterates_arrays()?)
    }

    /// The elements of an ordinary array without holes, when going through it gives just those.
    pub fn elements_of(&mut self, v: Value<'scope>) -> Result<Option<Vec<Value<'scope>>>, Error> {
        let Some(o) = v.as_object().filter(|o| o.is_array()) else { return Ok(None) };
        if !self.iterates_as_array(v)? {
            return Ok(None);
        }
        let n = o.array_length().unwrap_or(0) as usize;
        Ok(if n > o.elements().len() { None } else { (0..n).map(|i| o.elements().get(i)).collect() })
    }

    /// The arguments that `...v` stands for. When it is `safe`, the caller uses nothing it had once this returns: values may have moved.
    pub fn spread(&mut self, v: Value<'scope>, safe: bool) -> Result<Vec<Value<'scope>>, Error> {
        if let Some(elements) = self.elements_of(v)? {
            return Ok(elements);
        }
        let iterator =
            self.iterator_or(v, safe, |a, v| if v.is_nullish() { a.not_iterable(v) } else { a.throw(ErrorKind::Type, "Spread syntax requires ...iterable[Symbol.iterator] to be a function") })?;
        let next = self.get_named(iterator, "next")?;
        let it = IterRecord { iterator, next };
        if safe { self.listed(it) } else { self.drain(it) }
    }

    pub fn to_list(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        if let Some(elements) = self.elements_of(v)? {
            return Ok(elements);
        }
        let it = self.get_iterator(v)?;
        self.drain(it)
    }

    fn drain(&mut self, it: IterRecord<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        let mut out = Vec::new();
        while let Some(x) = self.iterator_step(it)? {
            out.push(x);
        }
        Ok(out)
    }

    /// For a caller that uses nothing it had once this returns: values may have moved.
    pub fn for_in_keys(&mut self, v: Value<'scope>) -> Result<Vec<Value<'scope>>, Error> {
        if v.is_nullish() {
            return Ok(Vec::new());
        }
        let o = self.to_object(v)?;
        let mark = self.handles.len();
        self.handles.push(o.into());
        let keys = self.for_in_keys_of(mark);
        self.handles.truncate(mark);
        keys
    }

    /// The keys of the object held at `mark` and of its prototypes, which takes its place one after the other. The names seen are held after it, as traps of
    /// proxies can be collected in.
    fn for_in_keys_of(&mut self, mark: usize) -> Result<Vec<Value<'scope>>, Error> {
        let mut enumerable = Vec::new();
        let object = |a: &Self| a.handles[mark].as_object().expect("an object stays one");
        loop {
            let (keys, seen) = (self.own_property_keys_safe(object(self))?, mark + 1 + enumerable.len());
            self.handles.extend(keys.into_iter().filter(|k| matches!(k, PropertyKey::String(_))).map(Value::from));
            // Those of this object that none before it had move up. It has none twice
            for i in seen..self.handles.len() {
                let PropertyKey::String(s) = PropertyKey::held(self.handles[i]) else { continue };
                let end = mark + 1 + enumerable.len();
                if self.handles[mark + 1..seen].iter().any(|x| matches!(x.kind(), ValueKind::String(x) if *x == *s)) {
                    continue;
                }
                self.handles[end] = s.into();
                enumerable.push(self.get_own_property_safe(object(self), Key::Str(s.name()))?.is_some_and(|p| p.enumerable));
            }
            self.handles.truncate(mark + 1 + enumerable.len());
            let Some(proto) = self.get_prototype_of_safe(object(self))? else { break };
            self.handles[mark] = proto.into();
        }
        Ok(self.handles[mark + 1..].iter().zip(enumerable).filter_map(|(&k, yes)| yes.then_some(k)).collect())
    }
}
