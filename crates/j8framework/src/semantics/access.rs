//! Making objects, and reading, writing and deleting their properties.

use super::errors::ErrorKind;
use super::numbers::{IndexText, index_of_number, index_of_str, number_text};
use crate::ScopeLocal;
use crate::ValueKind;
use crate::{Descriptor, Error, JsObject, JsString, JsSymbol, Key, ObjectData, ObjectKind, Property, PropertyKey, Scope, Slot, Value};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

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
        if holder.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(holder, "read", &k));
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
            Some(o) => self.object_get(o, key, receiver),
            None => Ok(Value::Undefined),
        }
    }

    pub fn object_get(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        let mut cur = o;
        loop {
            let fast = cur.has_ordinary_properties().then(|| (cur.own_slot(self.mc, key), cur.proto()));
            match fast {
                Some((Some(p), _)) => {
                    return match p.slot {
                        Slot::Data(v) => Ok(v),
                        Slot::Accessor { get: Some(g), .. } => self.call(g.into(), receiver, &[]),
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
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_get(t, h, key, receiver);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                return Ok(self.typed_get(cur, i).unwrap_or_default());
            }
            if let (Some(b), Key::Str(k)) = (Self::namespace_export(cur, key), key) {
                return match b {
                    Some(b) => self.binding_value(b, k),
                    None => Ok(Value::Undefined),
                };
            }
            if let Some(p) = self.get_own_property(cur, key)? {
                return match p.slot {
                    Slot::Data(v) => Ok(v),
                    Slot::Accessor { get: Some(g), .. } => self.call(g.into(), receiver, &[]),
                    Slot::Accessor { get: None, .. } => Ok(Value::Undefined),
                };
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => return Ok(Value::Undefined),
            }
        }
    }

    pub fn get(&mut self, holder: Value<'scope>, key: &str, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Str(key), receiver)
    }

    pub fn get_named(&mut self, target: Value<'scope>, key: &str) -> Result<Value<'scope>, Error> {
        self.get_key(target, Key::Str(key), target)
    }

    pub fn property_key(&mut self, key: Value<'scope>) -> Result<JsString<'scope>, Error> {
        self.to_string(key)
    }

    pub fn get_symbol(&mut self, holder: Value<'scope>, key: JsSymbol<'scope>, receiver: Value<'scope>) -> Result<Value<'scope>, Error> {
        self.get_key(holder, Key::Sym(key), receiver)
    }

    pub fn set_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(target, "set", &k));
        }
        match self.proto_of(target) {
            Some(o) => self.object_set(o, key, value, receiver),
            None => Ok(false),
        }
    }

    pub fn object_set(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>) -> Result<bool, Error> {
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
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_set(t, h, key, value, receiver);
            }
            if matches!(cur.borrow().kind, ObjectKind::ModuleNamespace(_)) {
                return Ok(false);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                if Self::typed_is_immutable(cur) {
                    return Ok(false);
                }
                if matches!(receiver.kind(), ValueKind::Object(r) if ScopeLocal::ptr_eq(r, cur)) {
                    self.typed_set(cur, i, value)?;
                    return Ok(true);
                }
                if !Self::typed_has(cur, i) {
                    return Ok(true);
                }
            }
            if let Some(p) = self.get_own_property(cur, key)? {
                break Some(p);
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => break None,
            }
        };
        match found {
            Some(Property { slot: Slot::Accessor { set: Some(s), .. }, .. }) => {
                self.call(s.into(), receiver, &[value])?;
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

    pub(crate) fn try_set_symbol(&mut self, target: Value<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> Result<bool, Error> {
        self.set_key(target, Key::Sym(key), value, target)
    }

    pub fn has_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_has(target, k);
        }
        let Some(o) = target.as_object() else {
            let what = match key.kind() {
                ValueKind::Symbol(_) => String::from("a symbol"),
                k => format!("'{}'", &**self.to_string(k.into())?),
            };
            let t = self.to_string(target)?;
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for {what} in {}", &**t)));
        };
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.has_key(o, Key::Sym(k)),
            PropertyKey::String(k) => self.has_key(o, Key::Str(&k)),
        }
    }

    pub fn has_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        let mut cur = o;
        loop {
            if let Some(parts) = self.proxy_parts(cur) {
                let (t, h) = parts?;
                return self.proxy_has(t, h, key);
            }
            if let Some(i) = Self::typed_numeric(cur, key) {
                return Ok(Self::typed_has(cur, i));
            }
            if let Some(b) = Self::namespace_export(cur, key) {
                return Ok(b.is_some());
            }
            if self.get_own_property(cur, key)?.is_some() {
                return Ok(true);
            }
            match self.get_prototype_of(cur)? {
                Some(n) => cur = n,
                None => return Ok(false),
            }
        }
    }

    pub fn delete_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "delete", &k));
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.delete_key(target, Key::Sym(k)),
            PropertyKey::String(k) => self.delete_key(target, Key::Str(&k)),
        }
    }

    pub(crate) fn delete_key(&mut self, target: Value<'scope>, key: Key<'_, 'scope>) -> Result<bool, Error> {
        if target.is_nullish() {
            let k = self.key_text(key);
            return Err(self.nullish_error(target, "delete", &k));
        }
        let o = self.to_object(target)?;
        self.delete_property(o, key)
    }

    pub fn define_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_define(o.into(), k, prop);
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.define_key(o, Key::Sym(k), prop),
            PropertyKey::String(k) => self.define_key(o, Key::Str(&k), prop),
        }
    }

    pub fn define_accessor_keyed(&mut self, o: JsObject<'scope>, key: Value<'scope>, f: JsObject<'scope>, setter: bool, enumerable: bool) -> Result<(), Error> {
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.define_accessor_key(o, Key::Sym(k), f, setter, enumerable),
            PropertyKey::String(k) => self.define_accessor_key(o, Key::Str(&k), f, setter, enumerable),
        }
        Ok(())
    }

    pub fn get_keyed(&mut self, target: Value<'scope>, key: Value<'scope>) -> Result<Value<'scope>, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            if k.private {
                return self.private_get(target, k);
            }
            return self.get_symbol(target, k, target);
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
            return Ok(self.typed_load(k, &view, x + 0.0).unwrap_or_default());
        }
        if let (ValueKind::String(s), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(u) = index_of_number(x).and_then(|i| s.code_unit(i as usize))
        {
            return Ok(self.unit_string(u).into());
        }
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "read", &k));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.get_named(target, IndexText::new(i).as_str());
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.get_symbol(target, k, target),
            PropertyKey::String(k) => self.get_named(target, &k),
        }
    }

    pub(crate) fn try_set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<bool, Error> {
        if let (ValueKind::Object(o), Some(i)) = (target.kind(), index_of_str(key))
            && o.write_index(self.mc, i, value)
        {
            return Ok(true);
        }
        self.set_key(target, Key::Str(key), value, target)
    }

    pub fn set_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>) -> Result<(), Error> {
        if self.try_set_named(target, key, value)? { Ok(()) } else { Err(self.set_failure(target, key)) }
    }

    pub(crate) fn try_set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<bool, Error> {
        if let ValueKind::Symbol(k) = key.kind() {
            return self.try_set_symbol(target, k, value);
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
                return Ok(self.typed_store_number(k, &view, x + 0.0, v));
            }
            if Self::typed_is_immutable(o) {
                return Ok(false);
            }
            self.typed_set(o, x + 0.0, value)?;
            return Ok(true);
        }
        if target.is_nullish() {
            let k = self.to_string(key)?;
            return Err(self.nullish_error(target, "set", &k));
        }
        if let (ValueKind::Object(_), ValueKind::Number(x)) = (target.kind(), key.kind())
            && let Some(i) = index_of_number(x)
        {
            return self.try_set_named(target, IndexText::new(i).as_str(), value);
        }
        match self.to_property_key(key)? {
            PropertyKey::Symbol(k) => self.try_set_symbol(target, k, value),
            PropertyKey::String(k) => self.try_set_named(target, &k, value),
        }
    }

    pub fn set_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>) -> Result<(), Error> {
        if self.try_set_keyed(target, key, value)? {
            Ok(())
        } else {
            let k = match key.kind() {
                ValueKind::Symbol(s) => self.symbol_descriptive(s),
                k => self.to_string(k.into())?,
            };
            Err(self.read_only(&k))
        }
    }

    pub fn put_named(&mut self, target: Value<'scope>, key: &str, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if strict { self.set_named(target, key, value) } else { self.try_set_named(target, key, value).map(drop) }
    }

    pub fn put_keyed(&mut self, target: Value<'scope>, key: Value<'scope>, value: Value<'scope>, strict: bool) -> Result<(), Error> {
        if let Some(k) = Self::private_key(key) {
            return self.private_set(target, k, value);
        }
        if strict { self.set_keyed(target, key, value) } else { self.try_set_keyed(target, key, value).map(drop) }
    }

    pub fn define(&mut self, o: JsObject<'scope>, key: &str, prop: Property<'scope>) -> Result<(), Error> {
        self.define_key(o, Key::Str(key), prop)
    }

    pub(crate) fn define_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, prop: Property<'scope>) -> Result<(), Error> {
        if self.define_own_property(o, key, prop.into())? {
            Ok(())
        } else {
            let k = self.key_text(key);
            Err(self.throw(ErrorKind::Type, &format!("Cannot define property {k}, object is not extensible")))
        }
    }

    fn define_accessor_key(&mut self, o: JsObject<'scope>, key: Key<'_, 'scope>, f: JsObject<'scope>, setter: bool, enumerable: bool) {
        let (mut get, mut set) = match o.borrow().own_slot(self.mc, key).map(|p| p.slot) {
            Some(Slot::Accessor { get, set }) => (get, set),
            _ => (None, None),
        };
        if setter {
            set = Some(f);
        } else {
            get = Some(f);
        }
        o.borrow_mut(self.mc).store(key, Property { slot: Slot::Accessor { get, set }, enumerable, writable: true, configurable: true });
    }

    pub fn has_property(&mut self, target: Value<'scope>, key: &str) -> Result<bool, Error> {
        let Some(o) = target.as_object() else {
            let what = self.to_string(target)?;
            return Err(self.throw(ErrorKind::Type, &format!("Cannot use 'in' operator to search for '{key}' in {}", &**what)));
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

    /// A native loop over an array-like (indexOf, join, reverse and the like) runs no script, yet may walk up to
    /// 2^53 − 1 indices. Every index access that misses the elements comes here first: a terminating isolate stops
    /// the loop. One relaxed load, beside the key this access formats anyway.
    #[inline]
    fn awake_for_index(&self) -> Result<(), Error> {
        if self.stop.observe() { Err(Error::Terminated) } else { Ok(()) }
    }

    pub fn get_index(&mut self, o: Value<'scope>, i: f64) -> Result<Value<'scope>, Error> {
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
        if let (ValueKind::Object(x), Some(n)) = (o.kind(), index_of_number(i))
            && x.write_index(self.mc, n, v)
        {
            return Ok(());
        }
        self.awake_for_index()?;
        self.set_named(o, &Self::index_key(i), v)
    }

    pub fn has_index(&mut self, o: JsObject<'scope>, i: f64) -> Result<bool, Error> {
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
        if self.delete_property(o, Key::Str(&k))? { Ok(()) } else { Err(self.throw(ErrorKind::Type, &format!("Cannot delete property '{k}' of {}", "[object Array]"))) }
    }

    pub fn create_index(&mut self, o: JsObject<'scope>, i: f64, v: Value<'scope>) -> Result<(), Error> {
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

    pub fn copy_data(&mut self, target: JsObject<'scope>, src: Value<'scope>, exclude: &[JsString<'scope>]) -> Result<(), Error> {
        if src.is_nullish() {
            return Ok(());
        }
        let from = self.to_object(src)?;
        for k in self.own_property_keys(from)? {
            if let PropertyKey::String(s) = k
                && exclude.iter().any(|e| ***e == **s)
            {
                continue;
            }
            let key = k.key();
            if self.get_own_property(from, key)?.is_some_and(|p| p.enumerable) {
                let v = self.get_key(from.into(), key, from.into())?;
                self.create_data_property_or_throw(target, key, v)?;
            }
        }
        Ok(())
    }

    pub fn create_this(&mut self, new_target: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let proto = match (self.get_named(new_target, "prototype")?).kind() {
            ValueKind::Object(p) => p,
            _ => self.context.object_proto,
        };
        Ok(ObjectData { proto: Some(proto), ..ObjectData::default() }.alloc(self.mc))
    }
}
