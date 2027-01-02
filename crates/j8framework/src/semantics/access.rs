//! Making objects, and reading, writing and deleting their properties.

use super::errors::ErrorKind;
use super::numbers::{IndexText, index_of_number, index_of_str, number_text};
use super::proxy::Exotic;
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Descriptor, Error, HiddenSurrogates, JsObject, JsSymbol, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, Slot, Value};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// How a value is stored.
#[derive(Clone, Copy)]
pub(super) struct Put {
    /// The caller uses nothing it had once the store returns, so a setter or a proxy's trap can be collected in.
    pub(super) safe: bool,
    /// A store that is refused throws.
    pub(super) strict: bool,
}

impl Put {
    const PLAIN: Self = Self { safe: false, strict: false };
}

/// The properties [`Scope::each_enumerable_safe`] goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enumerable {
    All,
    /// All but those whose names are held after the first value
    Unnamed,
    /// Those whose keys are strings
    Strings,
    /// The same, without reading them
    Keys,
}

impl<'scope> Scope<'scope, '_> {
    pub fn object(&self) -> JsObject<'scope> {
        ObjectData { proto: Some(self.context.object_proto), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn object_with(&self, capacity: usize) -> JsObject<'scope> {
        ObjectData::ordinary(self.mc, Some(self.context.object_proto), capacity)
    }

    pub fn array(&self, items: Vec<Value<'scope>>) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::Array, elements: items, proto: Some(self.context.array_proto), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn array_from_slice(&self, items: &[Value<'scope>]) -> JsObject<'scope> {
        let o = ObjectData { kind: ObjectKind::Array, proto: Some(self.context.array_proto), ..ObjectData::default() }.alloc(self.mc);
        if !items.is_empty() {
            o.elements().replace(self.mc, items);
        }
        o
    }

    pub(super) fn proto_of(&self, v: Value<'scope>) -> Option<JsObject<'scope>> {
        match v.kind() {
            ValueKind::String(_) => Some(self.context.string_proto),
            ValueKind::Number(_) => Some(self.context.number_proto),
            ValueKind::Bool(_) => Some(self.context.boolean_proto),
            ValueKind::Symbol(_) => Some(self.context.symbol_proto),
            ValueKind::BigInt(_) => Some(self.context.bigint_proto),
            ValueKind::Object(o) => Some(o),
            ValueKind::Undefined | ValueKind::Null | ValueKind::Uninit => None,
        }
    }

    pub fn get_key(&mut self, holder: Value<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key_in(holder, key, receiver, false)
    }

    /// `safe`: the caller uses nothing it had once this returns, so a getter or a proxy's trap can be collected in.
    #[inline]
    pub(super) fn get_key_in(&mut self, holder: Value<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>, safe: bool) -> Result<Value<'scope>, Error> {
        if holder.is_nullish() {
            return Err(self.cannot_read(holder, self.key_value(key)));
        }
        if let (ValueKind::String(s), Key::Str(k)) = (holder.kind(), key) {
            if k == "length" {
                return Ok(f64::from(u32::try_from(s.utf16_len()).unwrap_or(u32::MAX)).into());
            }
            if let Some(i) = index_of_str(k)
                && let Some(u) = s.code_unit(i as usize)
            {
                return Ok(self.unit_string(u).into());
            }
        }
        match self.proto_of(holder) {
            Some(o) => self.object_get_in(o, key, receiver, safe),
            None => Ok(Value::Undefined),
        }
    }

    pub fn object_get(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.object_get_in(o, key, receiver, false)
    }

    /// [`Self::object_get`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn object_get_safe(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.object_get_in(o, key, receiver, true)
    }

    pub(super) fn object_get_in(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>, safe: bool) -> Result<Value<'scope>, Error> {
        let mut cur = o;
        loop {
            let fast = cur.has_ordinary_properties().then(|| (cur.own_slot(self.mc, key), cur.proto()));
            match fast {
                Some((Some(p), _)) => {
                    return match p.slot {
                        Slot::Data(v) => Ok(v),
                        Slot::Accessor { get: Some(g), .. } => self.accessor_call(g, receiver, &[], safe),
                        Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                    };
                }
                Some((None, Some(proto))) => {
                    cur = proto;
                    continue;
                }
                Some((None, None)) => return Ok(Value::Undefined),
                None => {}
            }
            match self.exotic(cur, key)? {
                Exotic::Proxy(t, h) => return self.proxy_get(t, h, key, receiver, safe),
                Exotic::Element(kind, view, i) => return Ok(self.typed_load(kind, &view, i).unwrap_or_default()),
                Exotic::Export(name, b) => return Ok(self.namespace_own(b, name)?.and_then(|p| p.value()).unwrap_or_default()),
                Exotic::No | Exotic::NamespaceSymbol | Exotic::Opaque => {}
            }
            if let Some(p) = self.own_beside_exotic(cur, key) {
                return match p.slot {
                    Slot::Data(v) => Ok(v),
                    Slot::Accessor { get: Some(g), .. } => self.accessor_call(g, receiver, &[], safe),
                    Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                };
            }
            match cur.proto() {
                Some(n) => cur = n,
                None => return Ok(Value::Undefined),
            }
        }
    }

    /// Out of line, so that reading and storing plain properties keep to a small frame.
    #[inline(never)]
    fn accessor_call(&mut self, f: JsObject<'scope>, receiver: Value<'scope>, args: &[Value<'scope>], safe: bool) -> Result<Value<'scope>, Error> {
        self.call_in(f.into(), receiver, args, safe)
    }

    pub(super) fn call_in(&mut self, f: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>], safe: bool) -> Result<Value<'scope>, Error> {
        if safe { self.call_safe(f, this, args) } else { self.call(f, this, args) }
    }

    pub fn get(&mut self, holder: Value<'scope>, key: &str, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Str(key), receiver)
    }

    pub fn get_named(&mut self, target: Value<'scope>, key: &str) -> Result<Value<'scope>, Error> {
        self.get_key(target, Key::Str(key), target)
    }

    /// What [`Self::get_named`] gives when a value has it, and not an accessor, a proxy or another object that is asked in its own way.
    pub fn peek_named(&self, target: Value<'scope>, key: &str) -> Option<Value<'scope>> {
        // Of no array, string or typed array an element or the length
        let name = key != "length" && key.starts_with(|c: char| c.is_ascii_lowercase() || c == '_' || c == '$');
        let first = self.proto_of(target).filter(|_| name || target.as_string().is_none());
        let mut next = Some(first?);
        while let Some(o) = next {
            let asked = || matches!(o.borrow().kind, ObjectKind::Proxy(_) | ObjectKind::ModuleNamespace(_) | ObjectKind::Opaque(_));
            if !o.has_ordinary_properties() && (!name || asked()) {
                return None;
            }
            match o.own_slot(self.mc, Key::Str(key)).map(|p| p.slot) {
                Some(Slot::Data(v)) => return Some(v),
                Some(Slot::Accessor { .. }) => return None,
                None => next = o.proto(),
            }
        }
        Some(Value::Undefined)
    }

    /// [`Self::get_named`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn get_named_safe(&mut self, target: Value<'scope>, key: &str) -> Result<Value<'scope>, Error> {
        self.get_key_in(target, Key::Str(key), target, true)
    }

    pub fn get_symbol(&mut self, holder: Value<'scope>, key: JsSymbol<'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Sym(key), receiver)
    }

    /// `GetMethod` (ECMA-262 7.3.10) for a well-known symbol; undefined when there is none.
    pub fn method_of(&mut self, v: Value<'scope>, key: JsSymbol<'scope>) -> Result<Value<'scope>, Error> {
        let f = self.get_symbol(v, key, v)?;
        if f.is_nullish() {
            return Ok(Value::Undefined);
        }
        if self.is_callable(f) {
            return Ok(f);
        }
        let name = self.symbol_descriptive(key);
        Err(self.throw(ErrorKind::Type, &alloc::format!("The {} method is not a function", &**name)))
    }

    pub fn set_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        self.set_key_in(target, key, value, receiver, Put::PLAIN)
    }

    #[inline]
    fn set_key_in(&mut self, target: Value<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>, put: Put) -> Result<bool, Error> {
        if target.is_nullish() {
            return Err(self.cannot_set(target, self.key_value(key)));
        }
        match self.proto_of(target) {
            Some(o) => self.object_set_in(o, key, value, receiver, put),
            None => Ok(false),
        }
    }

    /// [`Self::object_set`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn object_set_safe(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        self.object_set_in(o, key, value, receiver, Put { safe: true, strict: false })
    }

    pub fn object_set(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        self.object_set_in(o, key, value, receiver, Put::PLAIN)
    }

    #[inline]
    pub(super) fn object_set_in(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>, put: Put) -> Result<bool, Error> {
        let mut cur = o;
        let found = loop {
            let fast = cur.has_ordinary_properties().then(|| (cur.own_slot(self.mc, key), cur.proto()));
            match fast {
                Some((Some(p), _)) => break Some(p),
                Some((None, Some(proto))) => {
                    cur = proto;
                    continue;
                }
                Some((None, None)) => break None,
                None => {}
            }
            match self.exotic(cur, key)? {
                Exotic::Proxy(t, h) => return self.proxy_set(t, h, key, value, receiver, put),
                Exotic::Export(..) | Exotic::NamespaceSymbol => return Ok(false),
                Exotic::Opaque => return Err(self.opaque()),
                Exotic::Element(kind, view, i) => {
                    if Self::buffer_is_immutable(view.buffer) {
                        return Ok(false);
                    }
                    if matches!(receiver.kind(), ValueKind::Object(r) if ScopeLocal::ptr_eq(r, cur)) {
                        if put.safe { self.typed_set_safe(cur, i, value) } else { self.typed_set(cur, i, value) }?;
                        return Ok(true);
                    }
                    if !Self::view_has(kind, &view, i) {
                        return Ok(true);
                    }
                    // An element can be written, so what is left is up to the receiver, as when nothing was found
                    break None;
                }
                Exotic::No => {}
            }
            if let Some(p) = self.own_beside_exotic(cur, key) {
                break Some(p);
            }
            match cur.proto() {
                Some(n) => cur = n,
                None => break None,
            }
        };
        match found {
            Some(Property { slot: Slot::Accessor { set: Some(s), .. }, .. }) => {
                self.accessor_call(s, receiver, &[value], put.safe)?;
                return Ok(true);
            }
            Some(Property { slot: Slot::Accessor { set: None, .. }, .. } | Property { writable: false, .. }) => return Ok(false),
            _ => {}
        }
        let Some(r) = receiver.as_object() else { return Ok(false) };
        if let Some(done) = r.borrow_mut(self.mc).ordinary_put(key, value) {
            return Ok(done);
        }
        match self.get_own_property(r, key)? {
            Some(Property { slot: Slot::Accessor { .. }, .. } | Property { writable: false, .. }) => Ok(false),
            Some(_) => self.define_own_property(r, key, Descriptor::value(value)),
            None => self.create_data_property(r, key, value),
        }
    }

    pub fn has_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_has(target, k);
        }
        let Some(o) = target.as_object() else {
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for '{}' in {}", self.describe(key), self.describe(target))));
        };
        let k = self.to_property_key(key)?;
        self.has_key(o, k.key())
    }

    /// [`Self::has_keyed`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn has_keyed_safe(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if target.as_object().is_none() || Self::private_key(key).is_some() {
            return self.has_keyed(target, key);
        }
        let mut held = [target];
        let key = self.keeping(&mut held, |a| a.to_property_key_safe(key))?;
        self.has_key_safe(held[0].as_object().expect("an object stays one"), key.key())
    }

    pub fn has_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        self.has_key_in(o, key, false)
    }

    /// [`Self::has_key`] for a caller that uses nothing it had once this returns: a trap of a proxy can be collected in.
    pub fn has_key_safe(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        self.has_key_in(o, key, true)
    }

    pub(super) fn has_key_in(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, safe: bool) -> Result<bool, Error> {
        let mut cur = o;
        loop {
            match self.exotic(cur, key)? {
                Exotic::Proxy(t, h) => return self.proxy_has(t, h, key, safe),
                Exotic::Element(kind, view, i) => return Ok(Self::view_has(kind, &view, i)),
                Exotic::Export(_, b) => return Ok(b.is_some()),
                Exotic::No | Exotic::NamespaceSymbol | Exotic::Opaque => {}
            }
            if self.own_beside_exotic(cur, key).is_some() {
                return Ok(true);
            }
            match cur.proto() {
                Some(n) => cur = n,
                None => return Ok(false),
            }
        }
    }

    pub fn delete_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            return Err(self.throw(ErrorKind::Type, "Cannot convert undefined or null to object"));
        }
        let k = self.to_property_key(key)?;
        self.delete_key(target, k.key())
    }

    /// [`Self::delete_keyed`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn delete_keyed_safe(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if target.as_object().is_none() {
            return self.delete_keyed(target, key);
        }
        let mut held = [target];
        let key = self.keeping(&mut held, |a| a.to_property_key_safe(key))?;
        self.delete_property_safe(held[0].as_object().expect("an object stays one"), key.key())
    }

    pub(crate) fn delete_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            return Err(self.throw(ErrorKind::Type, "Cannot convert undefined or null to object"));
        }
        let o = self.to_object(target)?;
        self.delete_property(o, key)
    }

    pub fn define_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_define(o.into(), k, prop);
        }
        let k = self.to_property_key(key)?;
        self.define_key(o, k.key(), prop)
    }

    pub fn define_accessor_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, f: JsObject<'scope>, setter: bool, enumerable: bool) -> Result<(), Error> {
        let k = self.to_property_key(key)?;
        let (mut get, mut set) = match o.borrow().own_slot(self.mc, k.key()).map(|p| p.slot) {
            Some(Slot::Accessor { get, set }) => (get, set),
            _ => (None, None),
        };
        *(if setter { &mut set } else { &mut get }) = Some(f);
        o.borrow_mut(self.mc).store(k.key(), Property { slot: Slot::Accessor { get, set }, enumerable, writable: true, configurable: true });
        Ok(())
    }

    pub fn get_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_keyed_in(target, key, false)
    }

    /// Element `i` of an array or of a typed array of numbers, where it has one.
    #[inline]
    pub fn element(&self, o: JsObject<'scope>, i: f64) -> Option<Value<'scope>> {
        if o.is_array() { o.elements().get(index_of_number(i)? as usize) } else { Self::typed_number(o, i).map(Value::Number) }
    }

    /// Makes `v` element `i` of an array or of a typed array; false, with nothing changed, when it takes more than that.
    #[inline]
    pub fn put_element(&self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> bool {
        if o.is_array() { index_of_number(i).is_some_and(|i| o.write_index(self.mc, i, v)) } else { v.as_number().is_some_and(|x| self.typed_put_number(o, i, x)) }
    }

    /// [`Self::get_keyed`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn get_keyed_safe(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        if key.as_object().is_some() && !target.is_nullish() {
            let mut held = [target];
            let key = self.keeping(&mut held, |a| a.to_property_key_safe(key))?;
            return self.get_key_in(held[0], key.key(), held[0], true);
        }
        self.get_keyed_in(target, key, true)
    }

    fn get_keyed_in(&mut self, target: Value<'scope>, key: Value<'scope>, safe: bool) -> Result<Value<'scope>, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            if k.private_key().is_some() {
                return self.private_get(target, k);
            }
            return self.get_key_in(target, Key::Sym(k), target, safe);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && o.is_array()
            && let Some(i) = index_of_number(x)
            && let Some(v) = o.elements().get(i as usize)
        {
            return Ok(v);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some((k, view)) = Self::typed_array(o)
        {
            if let Some(v) = Self::typed_number(o, x) {
                return Ok(v.into());
            }
            return Ok(self.typed_load(k, &view, x + 0.0).unwrap_or_default());
        }
        if let (ValueKind::String(s), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(u) = index_of_number(x).and_then(|i| s.code_unit(i as usize))
        {
            return Ok(self.unit_string(u).into());
        }
        if target.is_nullish() {
            return Err(self.cannot_read(target, key));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.get_key_in(target, Key::Str(IndexText::new(i).as_str()), target, safe);
        }
        let k = self.to_property_key(key)?;
        self.get_key_in(target, k.key(), target, safe)
    }

    pub(crate) fn try_set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<bool, Error> {
        self.try_set_named_in(target, key, value, Put::PLAIN)
    }

    #[inline]
    fn try_set_named_in(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, put: Put) -> Result<bool, Error> {
        if let (ValueKind::Object(o), Some(i)) = (target.kind(), index_of_str(key))
            && o.write_index(self.mc, i, value)
        {
            return Ok(true);
        }
        self.set_key_in(target, Key::Str(key), value, target, put)
    }

    pub fn set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<(), Error> {
        self.set_named_in(target, key, value, Put { strict: true, ..Put::PLAIN })
    }

    fn set_named_in(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, put: Put) -> Result<(), Error> {
        if self.try_set_named_in(target, key, value, put)? { Ok(()) } else { Err(self.set_failure(target, Key::Str(key))) }
    }

    pub(crate) fn try_set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<bool, Error> {
        self.try_set_keyed_in(target, key, value, Put::PLAIN)
    }

    #[inline]
    fn try_set_keyed_in(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, put: Put) -> Result<bool, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            return self.set_key_in(target, Key::Sym(k), value, target, put);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
            && o.write_index(self.mc, i, value)
        {
            return Ok(true);
        }
        if let (ValueKind::Object(o), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some((k, view)) = Self::typed_array(o)
        {
            if let ValueKind::Number(v) = value.kind()
                && !k.is_bigint()
            {
                if self.typed_put_number(o, x, v) {
                    return Ok(true);
                }
                return Ok(self.typed_store_number(k, &view, x + 0.0, v));
            }
            if Self::typed_is_immutable(o) {
                return Ok(false);
            }
            if put.safe { self.typed_set_safe(o, x + 0.0, value) } else { self.typed_set(o, x + 0.0, value) }?;
            return Ok(true);
        }
        if target.is_nullish() {
            return Err(self.cannot_set(target, key));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.try_set_named_in(target, IndexText::new(i).as_str(), value, put);
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.set_key_in(target, Key::Sym(k), value, target, put),
            PropertyKey::String(k) => self.try_set_named_in(target, k.name(), value, put),
        }
    }

    pub fn set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<(), Error> {
        self.set_keyed_in(target, key, value, Put { strict: true, ..Put::PLAIN })
    }

    #[inline]
    fn set_keyed_in(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, put: Put) -> Result<(), Error> {
        // Only once, although a message needs it too
        let key = if key.as_object().is_some() && !target.is_nullish() { self.to_property_key(key)?.into() } else { key };
        if self.try_set_keyed_in(target, key, value, put)? { Ok(()) } else { Err(self.set_keyed_failure(target, key)) }
    }

    pub fn put_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if strict { self.set_named(target, key, value) } else { self.try_set_named(target, key, value).map(drop) }
    }

    /// [`Self::put_named`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn put_named_safe(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        let put = Put { safe: true, strict };
        if strict { self.set_named_in(target, key, value, put) } else { self.try_set_named_in(target, key, value, put).map(drop) }
    }

    pub fn put_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_set(target, k, value);
        }
        if strict { self.set_keyed(target, key, value) } else { self.try_set_keyed(target, key, value).map(drop) }
    }

    /// [`Self::put_keyed`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn put_keyed_safe(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if key.as_object().is_some() && !target.is_nullish() {
            let mut held = [target, value];
            let key = self.keeping(&mut held, |a| a.to_property_key_safe(key))?;
            return self.put_keyed_safe(held[0], key.into(), held[1], strict);
        }
        if let Some(k) = Self::private_key(key) {
            return self.private_set(target, k, value);
        }
        let put = Put { safe: true, strict };
        if strict { self.set_keyed_in(target, key, value, put) } else { self.try_set_keyed_in(target, key, value, put).map(drop) }
    }

    pub fn define(&mut self, o: JsObject<'scope>, key: &str, prop: Property<'scope>) -> Result<(), Error> {
        self.define_key(o, Key::Str(key), prop)
    }

    pub(crate) fn define_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if self.define_own_property(o, key, prop.into())? { Ok(()) } else { Err(self.define_failure(o, key)) }
    }

    pub fn has_property(&mut self, target: Value<'scope>, key: &str) -> Result<bool, Error> {
        let Some(o) = target.as_object() else {
            let what = self.to_string(target)?;
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for '{}' in {}", HiddenSurrogates::shown(key), &**what)));
        };
        self.has_key(o, Key::Str(key))
    }

    pub fn delete(&mut self, target: Value<'scope>, key: &str) -> Result<bool, Error> {
        self.delete_key(target, Key::Str(key))
    }

    pub fn length_of_array_like(&mut self, o: Value<'scope>) -> Result<f64, Error> {
        if let Some(x) = o.as_object()
            && let Some(n) = x.array_length()
        {
            return Ok(f64::from(n));
        }
        let len = self.get_named(o, "length")?;
        self.to_length(len)
    }

    pub(crate) fn index_key(i: f64) -> String {
        String::from(&*number_text(i))
    }

    /// A native loop over an array-like (indexOf, join, slice and the like) runs no script, yet may walk up to 2^53 − 1 indices. Every index access
    /// looks for a termination, and one that misses the elements comes here first and is paid for.
    #[inline]
    fn awake_for_index(&self) -> Result<(), Error> {
        self.work(1)
    }

    pub fn get_index(&mut self, o: Value<'scope>, i: f64) -> Result<Value<'scope>, Error> {
        self.check_stop()?;
        if let Some(x) = o.as_object()
            && matches!(x.borrow().kind, ObjectKind::TypedArray(..))
        {
            return Ok(self.typed_get(x, i).unwrap_or_default());
        }
        if let Some(x) = o.as_object()
            && x.is_array()
            && let Some(n) = index_of_number(i)
            && let Some(v) = x.elements().get(n as usize)
        {
            return Ok(v);
        }
        self.awake_for_index()?;
        self.get_named(o, &Self::index_key(i))
    }

    pub fn set_index(&mut self, o: Value<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        self.check_stop()?;
        if let (ValueKind::Object(x), Some(n)) = (o.kind(), index_of_number(i))
            && x.write_index(self.mc, n, v)
        {
            return Ok(());
        }
        if let Some(x) = o.as_object()
            && matches!(x.borrow().kind, ObjectKind::TypedArray(..))
            && !Self::typed_is_immutable(x)
        {
            return self.typed_set(x, i, v);
        }
        self.awake_for_index()?;
        self.set_named(o, &Self::index_key(i), v)
    }

    pub fn has_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<bool, Error> {
        self.check_stop()?;
        if o.is_array()
            && let Some(n) = index_of_number(i)
            && (n as usize) < o.elements().len()
        {
            return Ok(true);
        }
        self.awake_for_index()?;
        self.has_key(o, Key::Str(&Self::index_key(i)))
    }

    pub fn present_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<Option<Value<'scope>>, Error> {
        self.check_stop()?;
        if o.is_array()
            && let Some(n) = index_of_number(i)
            && let Some(v) = o.elements().get(n as usize)
        {
            return Ok(Some(v));
        }
        if self.has_index(o, i)? { self.get_index(o.into(), i).map(Some) } else { Ok(None) }
    }

    pub fn delete_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<(), Error> {
        self.awake_for_index()?;
        let k = Self::index_key(i);
        if self.delete_property(o, Key::Str(&k))? {
            return Ok(());
        }
        let k = self.string(&k);
        Err(self.delete_failure(o.into(), k.into()))
    }

    pub fn create_index(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
        self.check_stop()?;
        if let Some(n) = index_of_number(i) {
            let append = !o.non_extensible() && !o.length_readonly() && (o.sparse_length() <= n || !o.digit_keys());
            if o.is_array() {
                let (at, items) = (n as usize, o.elements());
                if at < items.len() {
                    items.set(self.mc, at, v);
                    return Ok(());
                }
                if at == items.len() && append {
                    items.push(self.mc, v);
                    return Ok(());
                }
            }
        }
        self.create_data_property_or_throw(o, Key::Str(&Self::index_key(i)), v)
    }

    pub fn is_array(&mut self, v: Value<'scope>) -> Result<bool, Error> {
        let Some(o) = v.as_object() else { return Ok(false) };
        if let Some(parts) = self.proxy_parts(o) {
            let (t, _) = parts?;
            return self.is_array(t.into());
        }
        Ok(o.is_array())
    }

    /// The target with the properties of `src` except those named, which may have moved as the getters and traps of `src` can be collected in.
    pub fn copy_data(&mut self, target: JsObject<'scope>, src: Value<'scope>, exclude: &[PropertyKey<'scope>]) -> Result<JsObject<'scope>, Error> {
        if src.is_nullish() {
            return Ok(target);
        }
        let from = self.to_object(src)?;
        let mut held: Vec<Value<'scope>> = core::iter::once(target.into()).chain(exclude.iter().map(|&k| k.into())).collect();
        self.each_enumerable_safe(from, &mut held, Enumerable::Unnamed, |a, held, key, v| {
            let target = a.handles[held].as_object().expect("an object stays one");
            a.create_data_property_or_throw(target, key.key(), v)
        })?;
        Ok(held[0].as_object().expect("an object stays one"))
    }

    /// Calls `each` with every own enumerable property of `from`, its key and its value (undefined when only keys are asked for). Everything the program
    /// runs meanwhile can be collected in: `held` is kept and updated, `each` finds it among the handles from the index it is given on, and may put more
    /// there, which are returned. `which` says what is left out.
    ///
    /// For a caller that uses nothing it had but `held` once this returns.
    pub fn each_enumerable_safe(
        &mut self,
        from: JsObject<'scope>,
        held: &mut [Value<'scope>],
        which: Enumerable,
        mut each: impl FnMut(&mut Self, usize, PropertyKey<'scope>, Value<'scope>) -> Result<(), Error>,
    ) -> Result<Vec<Value<'scope>>, Error> {
        let mark = self.handles.len();
        self.handles.push(from.into());
        self.handles.extend_from_slice(held);
        let (at, first) = (mark + 1, self.handles.len());
        let done = self.own_property_keys_safe(from).and_then(|keys| {
            let names = if which == Enumerable::Unnamed { at + 1..first } else { first..first };
            let strings = matches!(which, Enumerable::Keys | Enumerable::Strings);
            self.handles.extend(keys.into_iter().filter(|k| !strings || matches!(k, PropertyKey::String(_))).map(Value::from));
            let n = self.handles.len() - first;
            let from = |a: &Self| a.handles[mark].as_object().expect("an object stays one");
            for i in first..first + n {
                if self.handles[names.clone()].contains(&self.handles[i]) {
                    continue;
                }
                let key = PropertyKey::held(self.handles[i]);
                if !self.get_own_property_safe(from(self), key.key())?.is_some_and(|p| p.enumerable) {
                    continue;
                }
                let v = if which == Enumerable::Keys {
                    Value::Undefined
                } else {
                    let (o, key) = (from(self), PropertyKey::held(self.handles[i]));
                    self.get_key_in(o.into(), key.key(), o.into(), true)?
                };
                each(self, at, PropertyKey::held(self.handles[i]), v)?;
            }
            Ok(self.handles.split_off(first + n))
        });
        held.copy_from_slice(&self.handles[at..first]);
        self.handles.truncate(mark);
        done
    }

    pub fn create_this(&mut self, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => p,
            _ => self.context.object_proto,
        };
        Ok(ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(self.mc))
    }
}
