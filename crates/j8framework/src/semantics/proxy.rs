use crate::ValueKind;
use alloc::vec::Vec;

use super::access::Put;
use super::property::validate;
use super::typed::canonical_numeric;
use crate::{Descriptor, ElementKind, Error, ErrorKind, JsObject, Key, ObjectKind, Property, PropertyKey, ProxyData, ResolvedBinding, Scope, Slot, Value, ViewData};

/// Who answers for a key of an object, where that is not the properties it has.
pub(super) enum Exotic<'k, 'scope> {
    No,
    /// The target and the handler
    Proxy(JsObject<'scope>, JsObject<'scope>),
    /// A numeric key of a typed array, whether or not there is such an element
    Element(ElementKind, ViewData<'scope>, f64),
    /// A string key of a module namespace, and the export of that name
    Export(&'k str, Option<ResolvedBinding<'scope>>),
    /// A symbol key of a module namespace, which is a property that cannot be written
    NamespaceSymbol,
    /// Any key of an object that has no properties and refuses changes
    Opaque,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    GetPrototypeOf,
    SetPrototypeOf,
    IsExtensible,
    PreventExtensions,
    GetOwnPropertyDescriptor,
    DefineProperty,
    Has,
    Get,
    Set,
    DeleteProperty,
    OwnKeys,
    Apply,
    Construct,
}

impl Trap {
    pub fn name(self) -> &'static str {
        match self {
            Trap::GetPrototypeOf => "getPrototypeOf",
            Trap::SetPrototypeOf => "setPrototypeOf",
            Trap::IsExtensible => "isExtensible",
            Trap::PreventExtensions => "preventExtensions",
            Trap::GetOwnPropertyDescriptor => "getOwnPropertyDescriptor",
            Trap::DefineProperty => "defineProperty",
            Trap::Has => "has",
            Trap::Get => "get",
            Trap::Set => "set",
            Trap::DeleteProperty => "deleteProperty",
            Trap::OwnKeys => "ownKeys",
            Trap::Apply => "apply",
            Trap::Construct => "construct",
        }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub(crate) fn proxy_parts(&self, o: JsObject<'scope>) -> Option<Result<(JsObject<'scope>, JsObject<'scope>), Error>> {
        if o.is_plain() {
            return None;
        }
        match o.borrow().kind {
            ObjectKind::Proxy(p) => Some(self.proxy_ends(p)),
            _ => None,
        }
    }

    fn proxy_ends(&self, p: ProxyData<'scope>) -> Result<(JsObject<'scope>, JsObject<'scope>), Error> {
        match (p.target, p.handler) {
            (Some(t), Some(h)) => Ok((t, h)),
            _ => Err(self.throw(ErrorKind::Type, "Cannot perform operation on a revoked proxy")),
        }
    }

    /// Asks once what each operation on a property has to know first.
    #[inline]
    pub(super) fn exotic<'k>(&self, o: JsObject<'scope>, key: Key<'k, 'scope>) -> Result<Exotic<'k, 'scope>, Error> {
        if o.is_plain() { Ok(Exotic::No) } else { self.exotic_kind(o, key) }
    }

    fn exotic_kind<'k>(&self, o: JsObject<'scope>, key: Key<'k, 'scope>) -> Result<Exotic<'k, 'scope>, Error> {
        Ok(match (&o.borrow().kind, key) {
            (&ObjectKind::Proxy(p), _) => {
                let (t, h) = self.proxy_ends(p)?;
                Exotic::Proxy(t, h)
            }
            (&ObjectKind::TypedArray(kind, view), Key::Str(k)) => canonical_numeric(k).map_or(Exotic::No, |i| Exotic::Element(kind, view, i)),
            (ObjectKind::ModuleNamespace(exports), Key::Str(k)) => Exotic::Export(k, exports.iter().find(|(n, _)| *n.name() == *k).map(|&(_, b)| b)),
            (ObjectKind::ModuleNamespace(_), Key::Sym(_)) => Exotic::NamespaceSymbol,
            (ObjectKind::Opaque(_), _) => Exotic::Opaque,
            _ => Exotic::No,
        })
    }

    fn trap(&mut self, handler: JsObject<'scope>, trap: Trap) -> Result<Option<Value<'scope>>, Error> {
        self.check_stack()?;
        match (self.get_named(handler.into(), trap.name())?).kind() {
            ValueKind::Undefined | ValueKind::Null => Ok(None),
            f if self.is_callable(f.into()) => Ok(Some(f.into())),
            _ => Err(self.throw(ErrorKind::Type, &alloc::format!("proxy trap '{}' is not a function", trap.name()))),
        }
    }

    pub(crate) fn key_value(&self, key: Key<'_, 'scope>) -> Value<'scope> {
        match key {
            Key::Str(s) => self.name_string(s).into(),
            Key::Sym(s) => s.into(),
        }
    }

    /// The target a trap was called with, from the values held over the call.
    fn held_target(held: &[Value<'scope>]) -> JsObject<'scope> {
        held[0].as_object().expect("a proxy's target")
    }

    /// The target and the property key a trap was called with, from the values held over the call.
    fn held_property(held: &[Value<'scope>]) -> (JsObject<'scope>, PropertyKey<'scope>) {
        (Self::held_target(held), PropertyKey::held(held[1]))
    }

    fn invariant(&self, what: &str) -> Error {
        self.throw(ErrorKind::Type, &alloc::format!("proxy invariant violated: {what}"))
    }

    pub(crate) fn proxy_get_prototype_of(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, safe: bool) -> Result<Option<JsObject<'scope>>, Error> {
        let Some(trap) = self.trap(handler, Trap::GetPrototypeOf)? else { return self.get_prototype_of_in(target, safe) };
        let mut held = [target.into()];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into()]))?;
        let target = Self::held_target(&held);
        let proto = match r.kind() {
            ValueKind::Object(p) => Some(p),
            ValueKind::Null => None,
            _ => return Err(self.throw(ErrorKind::Type, "getPrototypeOf trap returned neither an object nor null")),
        };
        if self.is_extensible(target)? {
            return Ok(proto);
        }
        let target_proto = self.get_prototype_of(target)?;
        if Value::from_proto(proto) != Value::from_proto(target_proto) {
            return Err(self.invariant("getPrototypeOf of a non-extensible target must report its prototype"));
        }
        Ok(proto)
    }

    pub(crate) fn proxy_set_prototype_of(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, proto: Option<JsObject<'scope>>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::SetPrototypeOf)? else { return self.set_prototype_of_in(target, proto, safe) };
        let mut held = [target.into(), Value::from_proto(proto)];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), Value::from_proto(proto)]))?;
        let (target, proto) = (Self::held_target(&held), held[1].as_object());
        if !self.to_boolean(r) {
            return Ok(false);
        }
        if self.is_extensible(target)? {
            return Ok(true);
        }
        let target_proto = self.get_prototype_of(target)?;
        if Value::from_proto(proto) != Value::from_proto(target_proto) {
            return Err(self.invariant("setPrototypeOf on a non-extensible target must not change its prototype"));
        }
        Ok(true)
    }

    pub(crate) fn proxy_is_extensible(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::IsExtensible)? else { return self.is_extensible_in(target, safe) };
        let mut held = [target.into()];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into()]))?;
        let target = Self::held_target(&held);
        let r = self.to_boolean(r);
        if r != self.is_extensible(target)? {
            return Err(self.invariant("isExtensible must report the target's extensibility"));
        }
        Ok(r)
    }

    pub(crate) fn proxy_prevent_extensions(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::PreventExtensions)? else { return self.prevent_extensions_in(target, safe) };
        let mut held = [target.into()];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into()]))?;
        let target = Self::held_target(&held);
        let r = self.to_boolean(r);
        if r && self.is_extensible(target)? {
            return Err(self.invariant("preventExtensions returned true but the target is still extensible"));
        }
        Ok(r)
    }

    pub(crate) fn proxy_get_own_property(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, safe: bool) -> Result<Option<Property<'scope>>, Error> {
        let Some(trap) = self.trap(handler, Trap::GetOwnPropertyDescriptor)? else { return self.get_own_property_in(target, key, safe) };
        let k = self.key_value(key);
        let mut held = [target.into(), k];
        let result = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k]))?;
        let (target, key) = Self::held_property(&held);
        let key = key.key();
        if !matches!(result.kind(), ValueKind::Object(_) | ValueKind::Undefined) {
            return Err(self.throw(ErrorKind::Type, "getOwnPropertyDescriptor trap returned neither an object nor undefined"));
        }
        let target_desc = self.get_own_property(target, key)?;
        if result == Value::Undefined {
            let Some(td) = target_desc else { return Ok(None) };
            if !td.configurable {
                return Err(self.invariant("cannot report a non-configurable property as non-existent"));
            }
            if !self.is_extensible(target)? {
                return Err(self.invariant("cannot report an existing property of a non-extensible target as non-existent"));
            }
            return Ok(None);
        }
        let extensible = self.is_extensible(target)?;
        let desc = self.to_property_descriptor(result)?;
        let full = desc.complete();
        if validate(extensible, &full.into(), target_desc).is_none() {
            return Err(self.invariant("getOwnPropertyDescriptor reported an incompatible descriptor"));
        }
        if !full.configurable {
            match target_desc {
                None | Some(Property { configurable: true, .. }) => return Err(self.invariant("cannot report a configurable or missing property as non-configurable")),
                Some(td) if desc.writable == Some(false) && td.writable && matches!(td.slot, Slot::Data(_)) => {
                    return Err(self.invariant("cannot report a writable property as non-configurable and non-writable"));
                }
                _ => {}
            }
        }
        Ok(Some(full))
    }

    pub(crate) fn partial_descriptor_object(&mut self, d: &Descriptor<'scope>) -> Value<'scope> {
        let o = self.object();
        let data = o.borrow_mut(self.mc);
        if let Some(v) = d.value {
            o.set(self.mc, "value", v);
        }
        if let Some(w) = d.writable {
            o.set(self.mc, "writable", w.into());
        }
        if let Some(g) = d.get {
            o.set(self.mc, "get", g.map_or(Value::Undefined, Value::Object));
        }
        if let Some(s) = d.set {
            o.set(self.mc, "set", s.map_or(Value::Undefined, Value::Object));
        }
        if let Some(e) = d.enumerable {
            o.set(self.mc, "enumerable", e.into());
        }
        if let Some(c) = d.configurable {
            o.set(self.mc, "configurable", c.into());
        }
        drop(data);
        o.into()
    }

    pub(crate) fn proxy_define_own_property(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, mut desc: Descriptor<'scope>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::DefineProperty)? else { return self.define_own_property_in(target, key, desc, safe) };
        let k = self.key_value(key);
        let d = self.partial_descriptor_object(&desc);
        let function = |f: Option<Option<JsObject<'scope>>>| f.flatten().map_or(Value::Undefined, Value::Object);
        let mut held = [target.into(), k, desc.value.unwrap_or_default(), function(desc.get), function(desc.set)];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k, d]))?;
        let (target, key) = Self::held_property(&held);
        let key = key.key();
        desc.value = desc.value.map(|_| held[2]);
        desc.get = desc.get.map(|_| held[3].as_object());
        desc.set = desc.set.map(|_| held[4].as_object());
        if !self.to_boolean(r) {
            return Ok(false);
        }
        let target_desc = self.get_own_property(target, key)?;
        let extensible = self.is_extensible(target)?;
        let setting_config_false = desc.configurable == Some(false);
        match target_desc {
            None => {
                if !extensible {
                    return Err(self.invariant("cannot add a property to a non-extensible target"));
                }
                if setting_config_false {
                    return Err(self.invariant("cannot define a non-configurable property that does not exist on the target"));
                }
            }
            Some(td) => {
                if validate(extensible, &desc, Some(td)).is_none() {
                    return Err(self.invariant("defineProperty is incompatible with the target's property"));
                }
                if setting_config_false && td.configurable {
                    return Err(self.invariant("cannot define a configurable target property as non-configurable"));
                }
                if matches!(td.slot, Slot::Data(_)) && !td.configurable && td.writable && desc.writable == Some(false) {
                    return Err(self.invariant("cannot make a non-configurable writable property non-writable"));
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn proxy_has(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::Has)? else { return self.has_key_in(target, key, safe) };
        let k = self.key_value(key);
        let mut held = [target.into(), k];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k]))?;
        let (target, key) = Self::held_property(&held);
        let key = key.key();
        let r = self.to_boolean(r);
        if !r && let Some(td) = self.get_own_property(target, key)? {
            if !td.configurable {
                return Err(self.invariant("cannot report a non-configurable property as non-existent"));
            }
            if !self.is_extensible(target)? {
                return Err(self.invariant("cannot report a property of a non-extensible target as non-existent"));
            }
        }
        Ok(r)
    }

    pub(crate) fn proxy_get(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, receiver: Value<'scope>, safe: bool) -> Result<Value<'scope>, Error> {
        let Some(trap) = self.trap(handler, Trap::Get)? else { return self.object_get_in(target, key, receiver, safe) };
        let k = self.key_value(key);
        let mut held = [target.into(), k];
        let v = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k, receiver]))?;
        let (target, key) = Self::held_property(&held);
        if let Some(td) = self.get_own_property(target, key.key())?
            && !td.configurable
        {
            match td.slot {
                Slot::Data(x) if !td.writable && !v.same_value(x) => return Err(self.invariant("get must report the value of a non-writable, non-configurable property")),
                Slot::Accessor { get: None, .. } if v != Value::Undefined => return Err(self.invariant("get must report undefined for a non-configurable accessor without a getter")),
                _ => {}
            }
        }
        Ok(v)
    }

    pub(super) fn proxy_set(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, value: Value<'scope>, receiver: Value<'scope>, put: Put) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::Set)? else { return self.object_set_in(target, key, value, receiver, put) };
        let k = self.key_value(key);
        let mut held = [target.into(), k, value];
        let r = self.reenter(put.safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k, value, receiver]))?;
        let (target, key) = Self::held_property(&held);
        let value = held[2];
        if !self.to_boolean(r) {
            // The name the caller has may have moved
            return if put.safe && put.strict { Err(self.trap_refused("set", &self.key_text(key.key()))) } else { Ok(false) };
        }
        if let Some(td) = self.get_own_property(target, key.key())?
            && !td.configurable
        {
            match td.slot {
                Slot::Data(x) if !td.writable && !value.same_value(x) => return Err(self.invariant("cannot change a non-writable, non-configurable property")),
                Slot::Accessor { set: None, .. } => return Err(self.invariant("cannot set a non-configurable accessor without a setter")),
                _ => {}
            }
        }
        Ok(true)
    }

    pub(crate) fn proxy_delete(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, key: Key<'_, 'scope>, safe: bool) -> Result<bool, Error> {
        let Some(trap) = self.trap(handler, Trap::DeleteProperty)? else { return self.delete_property_in(target, key, safe) };
        let k = self.key_value(key);
        let mut held = [target.into(), k];
        let r = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into(), k]))?;
        let (target, key) = Self::held_property(&held);
        let key = key.key();
        if !self.to_boolean(r) {
            return Ok(false);
        }
        let Some(td) = self.get_own_property(target, key)? else { return Ok(true) };
        if !td.configurable {
            return Err(self.invariant("cannot delete a non-configurable property"));
        }
        if !self.is_extensible(target)? {
            return Err(self.invariant("cannot delete a property of a non-extensible target"));
        }
        Ok(true)
    }

    pub(crate) fn proxy_own_keys(&mut self, target: JsObject<'scope>, handler: JsObject<'scope>, safe: bool) -> Result<Vec<PropertyKey<'scope>>, Error> {
        let Some(trap) = self.trap(handler, Trap::OwnKeys)? else { return self.own_property_keys_in(target, safe) };
        let mut held = [target.into()];
        let arr = self.reenter(safe, &mut held, |a| a.call(trap, handler.into(), &[target.into()]))?;
        let target = Self::held_target(&held);
        if arr.as_object().is_none() {
            return Err(self.throw(ErrorKind::Type, "ownKeys trap result must be an object"));
        }
        let mut keys: Vec<PropertyKey<'scope>> = Vec::new();
        for v in self.list_from_array_like(arr)? {
            let k = match v.kind() {
                ValueKind::String(s) => PropertyKey::String(s),
                ValueKind::Symbol(s) => PropertyKey::Symbol(s),
                _ => return Err(self.throw(ErrorKind::Type, "ownKeys trap result must contain only strings and symbols")),
            };
            if keys.iter().any(|x| Self::same_key(x, &k)) {
                return Err(self.throw(ErrorKind::Type, "ownKeys trap result contains duplicate entries"));
            }
            keys.push(k);
        }
        let extensible = self.is_extensible(target)?;
        let target_keys = self.own_property_keys(target)?;
        let (mut configurable, mut fixed) = (Vec::new(), Vec::new());
        for k in target_keys {
            match self.get_own_property(target, k.key())? {
                Some(p) if !p.configurable => fixed.push(k),
                _ => configurable.push(k),
            }
        }
        if extensible && fixed.is_empty() {
            return Ok(keys);
        }
        let mut unchecked: Vec<PropertyKey<'scope>> = keys.clone();
        for k in &fixed {
            match unchecked.iter().position(|x| Self::same_key(x, k)) {
                Some(i) => _ = unchecked.remove(i),
                None => return Err(self.invariant("ownKeys must report every non-configurable key of the target")),
            }
        }
        if extensible {
            return Ok(keys);
        }
        for k in &configurable {
            match unchecked.iter().position(|x| Self::same_key(x, k)) {
                Some(i) => _ = unchecked.remove(i),
                None => return Err(self.invariant("ownKeys must report every key of a non-extensible target")),
            }
        }
        if !unchecked.is_empty() {
            return Err(self.invariant("ownKeys cannot report extra keys for a non-extensible target"));
        }
        Ok(keys)
    }

    fn same_key(a: &PropertyKey<'scope>, b: &PropertyKey<'scope>) -> bool {
        match (a, b) {
            (PropertyKey::String(x), PropertyKey::String(y)) => **x == **y,
            (PropertyKey::Symbol(x), PropertyKey::Symbol(y)) => crate::ScopeLocal::ptr_eq(*x, *y),
            _ => false,
        }
    }

    pub fn proxy_call(&mut self, o: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (target, handler) = self.proxy_parts(o).expect("a proxy")?;
        let Some(trap) = self.trap(handler, Trap::Apply)? else { return self.call_safe(target.into(), this, args) };
        let list = self.array(args.to_vec());
        self.call_safe(trap, handler.into(), &[target.into(), this, list.into()])
    }

    pub fn proxy_construct(&mut self, o: JsObject<'scope>, args: &[Value<'scope>], new_target: Value<'scope>) -> Result<Value<'scope>, Error> {
        let (target, handler) = self.proxy_parts(o).expect("a proxy")?;
        let Some(trap) = self.trap(handler, Trap::Construct)? else { return self.construct_safe(target.into(), args, new_target) };
        let list = self.array(args.to_vec());
        match (self.call_safe(trap, handler.into(), &[target.into(), list.into(), new_target])?).kind() {
            v @ ValueKind::Object(_) => Ok(v.into()),
            _ => Err(self.throw(ErrorKind::Type, "proxy [[Construct]] must return an object")),
        }
    }
}
