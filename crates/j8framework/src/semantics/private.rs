use crate::ValueKind;
use alloc::boxed::Box;

use crate::ScopeLocal;

/// How the descriptions of brands begin, as the messages about them show it.
const INSTANCE: &str = "an instance of class ";
const CLASS: &str = "class ";

use crate::{Error, ErrorKind, JsObject, JsSymbol, Property, Scope, Slot, SymbolData, Value};

impl<'scope> Scope<'scope, '_> {
    pub(crate) fn private_key(key: Value<'scope>) -> Option<JsSymbol<'scope>> {
        match key.kind() {
            ValueKind::Symbol(s) if s.private => Some(s),
            _ => None,
        }
    }

    pub fn private_name(&self, description: &str) -> JsSymbol<'scope> {
        self.mc.alloc(SymbolData { description: Some(Box::from(description)), private: true })
    }

    /// What only the objects with private methods of a class have. `of` is one with `of_instances` and else the class itself.
    pub fn private_brand(&self, class: &str, of_instances: bool) -> JsSymbol<'scope> {
        let class = if class.is_empty() { "anonymous" } else { class };
        self.private_name(&alloc::format!("{}{class}", if of_instances { INSTANCE } else { CLASS }))
    }

    /// A private name as messages show it: that of a brand is its class.
    pub(crate) fn private_label(key: JsSymbol<'scope>) -> &'scope str {
        let text = ScopeLocal::get(key).description.as_deref().unwrap_or("#");
        text.strip_prefix(INSTANCE).or_else(|| text.strip_prefix(CLASS)).unwrap_or(text)
    }

    #[cold]
    fn private_missing(&self, obj: Value<'scope>, key: JsSymbol<'scope>, write: bool) -> Error {
        let (text, label) = (ScopeLocal::get(key).description.as_deref().unwrap_or("#"), Self::private_label(key));
        let message = if obj.is_nullish() && !text.starts_with(CLASS) {
            let what = self.describe(obj);
            if write { alloc::format!("Cannot set properties of {what} (setting '{label}')") } else { alloc::format!("Cannot read properties of {what} (reading '{label}')") }
        } else if text.len() > label.len() {
            alloc::format!("Receiver must be {text}")
        } else if write {
            alloc::format!("Cannot write private member {label} to an object whose class did not declare it")
        } else {
            alloc::format!("Cannot read private member {label} from an object whose class did not declare it")
        };
        self.throw(ErrorKind::Type, &message)
    }

    fn private_twice(&self, key: JsSymbol<'scope>) -> Error {
        let label = Self::private_label(key);
        let brand = ScopeLocal::get(key).description.as_ref().is_some_and(|d| d.len() > label.len());
        let what = if brand { alloc::format!("private methods of class {label}") } else { label.into() };
        self.throw(ErrorKind::Type, &alloc::format!("Cannot initialize {what} twice on the same object"))
    }

    fn private_lookup(o: JsObject<'scope>, key: JsSymbol<'scope>) -> Option<Property<'scope>> {
        o.borrow().privates.iter().find_map(|&(k, p)| ScopeLocal::ptr_eq(k, key).then_some(p))
    }

    pub fn private_get(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>) -> Result<Value<'scope>, Error> {
        let Some(o) = obj.as_object() else { return Err(self.private_missing(obj, key, false)) };
        match Self::private_lookup(o, key).map(|p| p.slot) {
            Some(Slot::Data(v)) => Ok(v),
            Some(Slot::Accessor { get: Some(g), .. }) => self.call(g.into(), obj, &[]),
            Some(Slot::Accessor { get: None, .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("'{}' was defined without a getter", Self::private_label(key)))),
            None => Err(self.private_missing(obj, key, false)),
        }
    }

    pub fn private_set(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>, value: Value<'scope>) -> Result<(), Error> {
        let Some(o) = obj.as_object() else { return Err(self.private_missing(obj, key, true)) };
        match Self::private_lookup(o, key) {
            Some(Property { slot: Slot::Data(_), writable: true, .. }) => {
                let mut d = o.borrow_mut(self.mc);
                if let Some((_, p)) = d.privates.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
                    p.slot = Slot::Data(value);
                }
                Ok(())
            }
            Some(Property { slot: Slot::Data(_), .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("Private method {} is not writable", Self::private_label(key)))),
            Some(Property { slot: Slot::Accessor { set: Some(s), .. }, .. }) => self.call(s.into(), obj, &[value]).map(drop),
            Some(Property { slot: Slot::Accessor { set: None, .. }, .. }) => Err(self.throw(ErrorKind::Type, &alloc::format!("'{}' was defined without a setter", Self::private_label(key)))),
            None => Err(self.private_missing(obj, key, true)),
        }
    }

    pub(crate) fn private_define(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>, prop: Property<'scope>) -> Result<(), Error> {
        let Some(o) = obj.as_object() else { return Err(self.private_missing(obj, key, true)) };
        let existing = Self::private_lookup(o, key);
        if existing.is_none() && o.non_extensible() {
            return Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot define private field {} on a non-extensible object", Self::private_label(key))));
        }
        let merged = match (existing, prop.slot) {
            (None, _) => prop,
            (Some(Property { slot: Slot::Accessor { get, set }, .. }), Slot::Accessor { get: g2, set: s2 }) if (get.is_none() || g2.is_none()) && (set.is_none() || s2.is_none()) => {
                Property { slot: Slot::Accessor { get: get.or(g2), set: set.or(s2) }, ..prop }
            }
            _ => return Err(self.private_twice(key)),
        };
        let mut d = o.borrow_mut(self.mc);
        match d.privates.iter_mut().find(|(k, _)| ScopeLocal::ptr_eq(*k, key)) {
            Some((_, p)) => *p = merged,
            None => d.privates.push((key, merged)),
        }
        Ok(())
    }

    pub(crate) fn private_has(&mut self, obj: Value<'scope>, key: JsSymbol<'scope>) -> Result<bool, Error> {
        match obj.kind() {
            ValueKind::Object(o) => Ok(Self::private_lookup(o, key).is_some()),
            _ => {
                let what = self.describe(obj);
                Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot use 'in' operator to search for '{}' in {what}", Self::private_label(key))))
            }
        }
    }
}
