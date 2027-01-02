use alloc::boxed::Box;
use j8framework::ValueKind;

use j8framework::{Error, ErrorKind, HelperKind, HelperState, IterRecord, IteratorHelper, JsObject, Key, ObjectData, ObjectKind, Property, Scope, Slot, Value};

use crate::joint::Joints;
use crate::{Args, Installer};

pub(crate) struct Helpers;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const ITERATOR_PROTO: &str = "Cannot assign to this property of Iterator.prototype";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    Some,
    Every,
    Find,
}

impl Probe {
    fn name(self) -> &'static str {
        match self {
            Self::Some => "some",
            Self::Every => "every",
            Self::Find => "find",
        }
    }
}

impl Helpers {
    fn is_iterator_ctor(v: Value<'_>) -> bool {
        matches!(v.kind(), ValueKind::Object(f) if matches!(f.borrow().kind, ObjectKind::Native(n) if core::ptr::fn_addr_eq(n.f, Self::iterator as j8framework::NativeFn)))
    }

    fn iterator<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        if new_target == Value::Undefined || Self::is_iterator_ctor(new_target) {
            return Err(a.throw(ErrorKind::Type, "Abstract class Iterator not directly constructable"));
        }
        Ok(a.create_from_ctor(new_target, |c| c.iterator_proto, ObjectKind::Ordinary)?.into())
    }

    fn direct<'scope>(a: &mut Scope<'scope, '_>, o: Value<'scope>) -> Result<IterRecord<'scope>, Error> {
        let next = a.get_named(o, "next")?;
        Ok(IterRecord { iterator: o, next })
    }

    fn this_object<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>, method: &str) -> Result<Value<'scope>, Error> {
        match this.kind() {
            ValueKind::Object(_) => Ok(this),
            _ => Err(a.throw(ErrorKind::Type, &alloc::format!("Iterator.prototype.{method} called on non-object"))),
        }
    }

    fn reject<'scope>(a: &mut Scope<'scope, '_>, iterator: Value<'scope>, kind: ErrorKind, message: &str) -> Error {
        let e = a.throw(kind, message);
        a.iterator_close_abrupt(iterator, e)
    }

    fn callable<'scope>(a: &mut Scope<'scope, '_>, iterator: Value<'scope>, f: Value<'scope>) -> Result<(), Error> {
        if a.is_callable(f) {
            Ok(())
        } else {
            let e = a.not_callable(f);
            Err(a.iterator_close_abrupt(iterator, e))
        }
    }

    fn close_on<'scope, T>(a: &mut Scope<'scope, '_>, iterator: Value<'scope>, r: Result<T, Error>) -> Result<T, Error> {
        r.map_err(|e| a.iterator_close_abrupt(iterator, e))
    }

    fn make<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, kind: HelperKind, f: Value<'scope>, remaining: f64) -> Result<Value<'scope>, Error> {
        let underlying = Self::direct(a, this)?;
        let h = IteratorHelper { kind, state: HelperState::Start, underlying, f, remaining, counter: 0.0, inner: None };
        Ok(ObjectData { kind: ObjectKind::IteratorHelper(Box::new(h)), proto: Some(a.context.iterator_helper_proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn with_callback<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], kind: HelperKind) -> Result<Value<'scope>, Error> {
        let this = Self::this_object(a, this, kind.name())?;
        Self::callable(a, this, args.at(0))?;
        Self::make(a, this, kind, args.at(0), 0.0)
    }

    fn map<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with_callback(a, this, args, HelperKind::Map)
    }

    fn filter<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with_callback(a, this, args, HelperKind::Filter)
    }

    fn flat_map<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with_callback(a, this, args, HelperKind::FlatMap)
    }

    fn limited<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], kind: HelperKind) -> Result<Value<'scope>, Error> {
        let this = Self::this_object(a, this, kind.name())?;
        let n = a.to_number(args.at(0));
        let n = Self::close_on(a, this, n)?;
        let whole = libm::trunc(n);
        if n.is_nan() || whole < 0.0 || (whole.is_finite() && whole > MAX_SAFE_INTEGER) {
            let what = a.describe(args.at(0));
            return Err(Self::reject(a, this, ErrorKind::Range, &alloc::format!("{what} must be positive")));
        }
        Self::make(a, this, kind, Value::Undefined, whole)
    }

    fn take<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::limited(a, this, args, HelperKind::Take)
    }

    fn drop<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::limited(a, this, args, HelperKind::Drop)
    }

    pub(crate) fn flattenable<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, strings: bool) -> Result<IterRecord<'scope>, Error> {
        Self::flattenable_in(a, v, strings, false)
    }

    /// [`Self::flattenable`] for a caller that uses nothing it had once this returns: values may have moved.
    fn flattenable_safe<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, strings: bool) -> Result<IterRecord<'scope>, Error> {
        Self::flattenable_in(a, v, strings, true)
    }

    fn flattenable_in<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>, strings: bool, safe: bool) -> Result<IterRecord<'scope>, Error> {
        match v.kind() {
            ValueKind::Object(_) => {}
            ValueKind::String(_) if strings => {}
            _ => {
                let t = a.describe(v);
                return Err(a.throw(ErrorKind::Type, &alloc::format!("{t} is not iterable")));
            }
        }
        let method = a.get_symbol(v, a.context.symbols.iterator, v)?;
        let iterator = match (method.is_nullish(), safe) {
            (true, _) => v,
            (_, true) => a.call_safe(method, v, &[])?,
            (_, false) => a.call(method, v, &[])?,
        };
        if iterator.as_object().is_none() {
            return Err(a.throw(ErrorKind::Type, "the iterator is not an object"));
        }
        Self::direct(a, iterator)
    }

    /// One step of a helper, the object `o`, which can be collected in: both `o` and `h` are kept right.
    fn step<'scope>(a: &mut Scope<'scope, '_>, o: &mut JsObject<'scope>, h: &mut IteratorHelper<'scope>) -> Result<Option<Value<'scope>>, Error> {
        let inner = h.inner.unwrap_or(IterRecord { iterator: Value::Undefined, next: Value::Undefined });
        let mut held = [h.underlying.iterator, h.underlying.next, inner.iterator, inner.next, h.f, (*o).into(), Value::Undefined];
        let r = Self::step_held(a, &mut held, h);
        let [iterator, next, inner, inner_next, f, this, _] = held;
        h.underlying = IterRecord { iterator, next };
        h.inner = h.inner.map(|_| IterRecord { iterator: inner, next: inner_next });
        h.f = f;
        if let Some(this) = this.as_object() {
            *o = this;
        }
        r
    }

    /// [`Self::step`] with what `h` names in `held`, where it stays right. Of `h.inner` only that there is one counts.
    fn step_held<'scope>(a: &mut Scope<'scope, '_>, held: &mut [Value<'scope>; 7], h: &mut IteratorHelper<'scope>) -> Result<Option<Value<'scope>>, Error> {
        const UNDER: usize = 0;
        const INNER: usize = 2;
        const F: usize = 4;
        const VALUE: usize = 6;
        loop {
            match h.kind {
                HelperKind::Take if h.remaining == 0.0 => {
                    a.iterator_close(held[UNDER])?;
                    return Ok(None);
                }
                HelperKind::Drop => {
                    while h.remaining > 0.0 {
                        if h.remaining != f64::INFINITY {
                            h.remaining -= 1.0;
                        }
                        if a.iterator_step_held(held, UNDER)?.is_none() {
                            return Ok(None);
                        }
                    }
                }
                HelperKind::FlatMap if h.inner.is_some() => {
                    let r = a.iterator_step_held(held, INNER);
                    match Self::close_on(a, held[UNDER], r)? {
                        Some(v) => return Ok(Some(v)),
                        None => {
                            h.inner = None;
                            continue;
                        }
                    }
                }
                _ => {}
            }
            if h.kind == HelperKind::Take && h.remaining != f64::INFINITY {
                h.remaining -= 1.0;
            }
            let Some(v) = a.iterator_step_held(held, UNDER)? else { return Ok(None) };
            if matches!(h.kind, HelperKind::Take | HelperKind::Drop) {
                return Ok(Some(v));
            }
            held[VALUE] = v;
            let args = [v, h.counter.into()];
            h.counter += 1.0;
            let f = held[F];
            let r = a.holding(held, |a| a.call(f, Value::Undefined, &args)).0;
            let r = Self::close_on(a, held[UNDER], r)?;
            match h.kind {
                HelperKind::Map => return Ok(Some(r)),
                HelperKind::Filter if a.to_boolean(r) => return Ok(Some(held[VALUE])),
                HelperKind::FlatMap => {
                    let inner = a.keeping(held, |a| Self::flattenable_safe(a, r, false));
                    let inner = Self::close_on(a, held[UNDER], inner)?;
                    (held[INNER], held[INNER + 1]) = (inner.iterator, inner.next);
                    h.inner = Some(inner);
                }
                _ => {}
            }
        }
    }

    fn helper<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<(JsObject<'scope>, IteratorHelper<'scope>), Error> {
        match this.kind() {
            ValueKind::Object(o) => match &o.borrow().kind {
                ObjectKind::IteratorHelper(h) => Ok((o, **h)),
                _ => Err(a.throw(ErrorKind::Type, "Iterator Helper method called on an incompatible receiver")),
            },
            _ => Err(a.throw(ErrorKind::Type, "Iterator Helper method called on an incompatible receiver")),
        }
    }

    fn store<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, h: IteratorHelper<'scope>) {
        if let ObjectKind::IteratorHelper(x) = &mut o.borrow_mut(a.mc).kind {
            **x = h;
        }
    }

    fn joint(this: Value<'_>) -> Option<JsObject<'_>> {
        this.as_object().filter(|o| matches!(o.borrow().kind, ObjectKind::JointIterator(_)))
    }

    fn helper_next<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(o) = Self::joint(this) {
            return Joints::next(a, o);
        }
        let (mut o, mut h) = Self::helper(a, this)?;
        match h.state {
            HelperState::Running => return Err(a.throw(ErrorKind::Type, "Generator is already running")),
            HelperState::Done => return Ok(a.iter_result(Value::Undefined, true).into()),
            HelperState::Start | HelperState::Suspended => {}
        }
        Self::store(a, o, IteratorHelper { state: HelperState::Running, ..h });
        let r = Self::step(a, &mut o, &mut h);
        h.state = if matches!(r, Ok(Some(_))) { HelperState::Suspended } else { HelperState::Done };
        Self::store(a, o, h);
        match r? {
            Some(v) => Ok(a.iter_result(v, false).into()),
            None => Ok(a.iter_result(Value::Undefined, true).into()),
        }
    }

    fn helper_return<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if let Some(o) = Self::joint(this) {
            return Joints::finish(a, o);
        }
        let (o, h) = Self::helper(a, this)?;
        match h.state {
            HelperState::Running => return Err(a.throw(ErrorKind::Type, "Generator is already running")),
            HelperState::Done => return Ok(a.iter_result(Value::Undefined, true).into()),
            HelperState::Start | HelperState::Suspended => {}
        }
        Self::store(a, o, IteratorHelper { state: HelperState::Done, ..h });
        if let (HelperState::Suspended, Some(inner)) = (h.state, h.inner) {
            let r = a.iterator_close(inner.iterator);
            Self::close_on(a, h.underlying.iterator, r)?;
        }
        a.iterator_close(h.underlying.iterator)?;
        Ok(a.iter_result(Value::Undefined, true).into())
    }

    fn consumer<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, f: Value<'scope>, method: &str) -> Result<IterRecord<'scope>, Error> {
        let this = Self::this_object(a, this, method)?;
        Self::callable(a, this, f)?;
        Self::direct(a, this)
    }

    fn reduce<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let f = args.at(0);
        let it = Self::consumer(a, this, f, "reduce")?;
        let first = args.get(1).copied();
        a.repeating([it.iterator, it.next, first.unwrap_or_default()], f, Value::Undefined, |a, calls| {
            let mut counter = 0.0;
            if first.is_none() {
                let Some(v) = calls.step(a, 0)? else {
                    return Err(a.throw(ErrorKind::Type, "Reduce of empty iterator with no initial value"));
                };
                calls.held[2] = v;
                counter = 1.0;
            }
            while let Some(v) = calls.step(a, 0)? {
                let r = calls.call(a, &[calls.held[2], v, counter.into()]);
                calls.held[2] = Self::close_on(a, calls.held[0], r)?;
                counter += 1.0;
            }
            Ok(calls.held[2])
        })
    }

    fn join<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let this = Self::this_object(a, this, "join")?;
        let separator = match args.at(0).kind() {
            ValueKind::Undefined => Ok(a.string(",")),
            v => a.to_string(Value::from(v)),
        };
        let separator = Self::close_on(a, this, separator)?;
        let it = Self::direct(a, this)?;
        let mut out = j8framework::TextBuilder::new();
        let mut first = true;
        let mut held = [it.iterator, it.next, separator.into()];
        while let Some(v) = a.iterator_step_held(&mut held, 0)? {
            if !core::mem::take(&mut first)
                && let ValueKind::String(separator) = held[2].kind()
            {
                let fits = out.push_js(&separator).map_err(|_| a.string_too_long());
                Self::close_on(a, held[0], fits)?;
            }
            if !v.is_nullish() {
                let piece = a.keeping(&mut held, |a| a.to_string_safe(v));
                let piece = Self::close_on(a, held[0], piece)?;
                let fits = out.push_js(&piece).map_err(|_| a.string_too_long());
                Self::close_on(a, held[0], fits)?;
            }
        }
        Ok(a.try_name_string(out.name())?.into())
    }

    fn includes<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let this = Self::this_object(a, this, "includes")?;
        let mut skipped = match args.at(1).kind() {
            ValueKind::Undefined => 0.0,
            ValueKind::Number(n) if n.is_infinite() || libm::trunc(n) == n => n,
            _ => return Err(Self::reject(a, this, ErrorKind::Type, "skippedElements argument must be undefined or an integer")),
        };
        if skipped < 0.0 || (skipped.is_finite() && skipped > MAX_SAFE_INTEGER) {
            let what = a.describe(args.at(1));
            return Err(Self::reject(a, this, ErrorKind::Range, &alloc::format!("{what} must be positive")));
        }
        let it = Self::direct(a, this)?;
        let mut held = [it.iterator, it.next, args.at(0)];
        while let Some(v) = a.iterator_step_held(&mut held, 0)? {
            if skipped > 0.0 {
                skipped -= 1.0;
            } else if v == held[2] || v.same_value(held[2]) {
                a.iterator_close(held[0])?;
                return Ok(true.into());
            }
        }
        Ok(false.into())
    }

    fn to_array<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let this = Self::this_object(a, this, "toArray")?;
        let it = Self::direct(a, this)?;
        let list = a.listed(it)?;
        Ok(a.array(list).into())
    }

    fn for_each<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let f = args.at(0);
        let it = Self::consumer(a, this, f, "forEach")?;
        a.repeating([it.iterator, it.next], f, Value::Undefined, |a, calls| {
            let mut counter = 0.0;
            while let Some(v) = calls.step(a, 0)? {
                let r = calls.call(a, &[v, Value::from(counter)]);
                Self::close_on(a, calls.held[0], r)?;
                counter += 1.0;
            }
            Ok(Value::Undefined)
        })
    }

    fn probe<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], how: Probe) -> Result<Value<'scope>, Error> {
        let f = args.at(0);
        let it = Self::consumer(a, this, f, how.name())?;
        a.repeating([it.iterator, it.next, Value::Undefined], f, Value::Undefined, |a, calls| {
            let mut counter = 0.0;
            while let Some(v) = calls.step(a, 0)? {
                calls.held[2] = v;
                let r = calls.call(a, &[v, Value::from(counter)]);
                let hit = Self::close_on(a, calls.held[0], r)?;
                let out = match (how, a.to_boolean(hit)) {
                    (Probe::Some, true) => Some(Value::Bool(true)),
                    (Probe::Every, false) => Some(Value::Bool(false)),
                    (Probe::Find, true) => Some(calls.held[2]),
                    _ => None,
                };
                if let Some(out) = out {
                    a.iterator_close(calls.held[0])?;
                    return Ok(out);
                }
                counter += 1.0;
            }
            Ok(match how {
                Probe::Some => false.into(),
                Probe::Every => true.into(),
                Probe::Find => Value::Undefined,
            })
        })
    }

    fn some<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::probe(a, this, args, Probe::Some)
    }

    fn every<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::probe(a, this, args, Probe::Every)
    }

    fn find<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::probe(a, this, args, Probe::Find)
    }

    fn from<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let rec = Self::flattenable_safe(a, args.at(0), true)?;
        let inherits = match rec.iterator.kind() {
            ValueKind::Object(it) => {
                let mut cur = a.get_prototype_of(it)?;
                let mut found = false;
                while let Some(p) = cur {
                    if j8framework::ScopeLocal::ptr_eq(p, a.context.iterator_proto) {
                        found = true;
                        break;
                    }
                    cur = a.get_prototype_of(p)?;
                }
                found
            }
            _ => false,
        };
        if inherits {
            return Ok(rec.iterator);
        }
        Ok(ObjectData { kind: ObjectKind::WrappedIterator(rec), proto: Some(a.context.wrap_iterator_proto), ..ObjectData::default() }.alloc(a.mc).into())
    }

    fn wrapped<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<IterRecord<'scope>, Error> {
        match this.kind() {
            ValueKind::Object(o) => match o.borrow().kind {
                ObjectKind::WrappedIterator(r) => Ok(r),
                _ => Err(a.throw(ErrorKind::Type, "method called on an incompatible receiver")),
            },
            _ => Err(a.throw(ErrorKind::Type, "method called on an incompatible receiver")),
        }
    }

    fn wrapped_next<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::wrapped(a, this)?;
        a.call_safe(r.next, r.iterator, &[])
    }

    fn wrapped_return<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let r = Self::wrapped(a, this)?;
        let ret = a.get_named(r.iterator, "return")?;
        if ret.is_nullish() {
            return Ok(a.iter_result(Value::Undefined, true).into());
        }
        a.call_safe(ret, r.iterator, &[])
    }

    fn tag_get<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.string("Iterator").into())
    }

    fn ctor_get<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.context.global.own(a.mc, "Iterator").unwrap_or_default())
    }

    pub(crate) fn ignoring_setter<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, home: (JsObject<'scope>, &str), key: Key<'_, 'scope>, v: Value<'scope>) -> Result<Value<'scope>, Error> {
        let Some(o) = this.as_object() else {
            return Err(a.throw(ErrorKind::Type, "setter called on a non-object"));
        };
        if j8framework::ScopeLocal::ptr_eq(o, home.0) {
            return Err(a.throw(ErrorKind::Type, home.1));
        }
        if a.get_own_property(o, key)?.is_none() {
            a.create_data_property_or_throw(o, key, v)?;
        } else if !a.set_key(this, key, v, this)? {
            let k = a.key_text(key);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("Cannot assign to read only property '{k}'")));
        }
        Ok(Value::Undefined)
    }

    fn tag_set<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::ignoring_setter(a, this, (a.context.iterator_proto, ITERATOR_PROTO), Key::Sym(a.context.symbols.to_string_tag), args.at(0))
    }

    fn ctor_set<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::ignoring_setter(a, this, (a.context.iterator_proto, ITERATOR_PROTO), Key::Str("constructor"), args.at(0))
    }
}

impl Installer<'_, '_> {
    pub(crate) fn helpers(&mut self) {
        let r = self.context;
        let proto = r.iterator_proto;
        let ctor = r.named_native(self.mc, Helpers::iterator, "Iterator", 0);
        if let ObjectKind::Native(n) = &mut ctor.borrow_mut(self.mc).kind {
            n.constructor = true;
        }
        ctor.define(self.mc, "prototype", Property::fixed(proto.into()));
        self.set(r.global, "Iterator", ctor.into());
        self.method(ctor, "from", Helpers::from, 1);
        self.method(ctor, "concat", Joints::concat, 0);
        self.method(ctor, "zip", Joints::zip, 1);
        self.method(ctor, "zipKeyed", Joints::zip_keyed, 1);
        let methods: [(&str, j8framework::NativeFn, u32); 13] = [
            ("map", Helpers::map, 1),
            ("filter", Helpers::filter, 1),
            ("take", Helpers::take, 1),
            ("drop", Helpers::drop, 1),
            ("flatMap", Helpers::flat_map, 1),
            ("reduce", Helpers::reduce, 1),
            ("toArray", Helpers::to_array, 0),
            ("forEach", Helpers::for_each, 1),
            ("some", Helpers::some, 1),
            ("every", Helpers::every, 1),
            ("find", Helpers::find, 1),
            ("join", Helpers::join, 1),
            ("includes", Helpers::includes, 1),
        ];
        for (name, f, n) in methods {
            self.method(proto, name, f, n);
        }
        let accessor = |get: j8framework::NativeFn, set: j8framework::NativeFn, name: &str| {
            let g = r.named_native(self.mc, get, &alloc::format!("get {name}"), 0);
            let s = r.named_native(self.mc, set, &alloc::format!("set {name}"), 1);
            Property { slot: Slot::Accessor { get: Some(g), set: Some(s) }, enumerable: false, writable: false, configurable: true }
        };
        let ctor_prop = accessor(Helpers::ctor_get, Helpers::ctor_set, "constructor");
        proto.define(self.mc, "constructor", ctor_prop);
        let tag_prop = accessor(Helpers::tag_get, Helpers::tag_set, "[Symbol.toStringTag]");
        proto.borrow_mut(self.mc).define_symbol(r.symbols.to_string_tag, tag_prop);
        self.method(r.iterator_helper_proto, "next", Helpers::helper_next, 0);
        self.method(r.iterator_helper_proto, "return", Helpers::helper_return, 0);
        self.method(r.wrap_iterator_proto, "next", Helpers::wrapped_next, 0);
        self.method(r.wrap_iterator_proto, "return", Helpers::wrapped_return, 0);
    }
}
