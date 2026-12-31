//! `Iterator.concat`, `Iterator.zip` and `Iterator.zipKeyed`: iterators over several others.

use alloc::boxed::Box;
use alloc::vec::Vec;

use j8framework::{Error, ErrorKind, HelperState, IterRecord, Joint, JointIterator, JointMode, JsObject, Key, ObjectData, ObjectKind, PropertyKey, Scope, Value};

use crate::Args;
use crate::helpers::Helpers;

pub(crate) struct Joints;

/// What an abrupt end leaves behind while the iterators are closed: nothing, or the error that goes on.
type Ending = Result<(), Error>;

impl Joints {
    /// Closes the iterators, the last one first. The first error is the one that goes on.
    fn close_all<'scope>(a: &mut Scope<'scope, '_>, open: impl DoubleEndedIterator<Item = IterRecord<'scope>>, mut ending: Ending) -> Ending {
        for it in open.rev() {
            ending = match ending {
                Ok(()) => a.iterator_close(it.iterator),
                Err(e) => Err(a.iterator_close_abrupt(it.iterator, e)),
            };
        }
        ending
    }

    fn or_close<'scope, T>(a: &mut Scope<'scope, '_>, open: &[Option<IterRecord<'scope>>], r: Result<T, Error>) -> Result<T, Error> {
        match r {
            Ok(v) => Ok(v),
            Err(e) => match Self::close_all(a, open.iter().copied().flatten(), Err(e)) {
                Err(e) => Err(e),
                Ok(()) => Err(a.throw(ErrorKind::Type, "The iterator is closed")),
            },
        }
    }

    fn make<'scope>(a: &Scope<'scope, '_>, how: Joint<'scope>) -> Value<'scope> {
        let joint = JointIterator { state: HelperState::Start, how };
        ObjectData { kind: ObjectKind::JointIterator(Box::new(joint)), proto: Some(a.context.iterator_helper_proto), ..ObjectData::default() }.alloc(a.mc).into()
    }

    pub(crate) fn concat<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let mut rest = Vec::with_capacity(args.len());
        for &item in args {
            if item.as_object().is_none() {
                return Err(a.throw(ErrorKind::Type, "Iterator.concat called on non-object"));
            }
            let method = a.method_of(item, a.context.symbols.iterator)?;
            if method.is_nullish() {
                return Err(a.throw(ErrorKind::Type, &alloc::format!("{} is not iterable", a.describe(item))));
            }
            rest.push((method, item));
        }
        rest.reverse();
        Ok(Self::make(a, Joint::Concat { rest, inner: None }))
    }

    /// The mode, and the padding of the longest one.
    fn options<'scope>(a: &mut Scope<'scope, '_>, options: Value<'scope>) -> Result<(JointMode, Value<'scope>), Error> {
        if options == Value::Undefined {
            return Ok((JointMode::Shortest, Value::Undefined));
        }
        if options.as_object().is_none() {
            return Err(a.throw(ErrorKind::Type, "options called on non-object"));
        }
        let mode = a.get_named(options, "mode")?;
        let mode = match mode.as_string().as_ref().map(|s| &***s) {
            _ if mode == Value::Undefined => JointMode::Shortest,
            Some("shortest") => JointMode::Shortest,
            Some("longest") => JointMode::Longest,
            Some("strict") => JointMode::Strict,
            _ => return Err(a.throw(ErrorKind::Type, "Iterator.zip mode must be 'shortest', 'longest', or 'strict'")),
        };
        if mode != JointMode::Longest {
            return Ok((mode, Value::Undefined));
        }
        let padding = a.get_named(options, "padding")?;
        if padding != Value::Undefined && padding.as_object().is_none() {
            return Err(a.throw(ErrorKind::Type, "padding called on non-object"));
        }
        Ok((mode, padding))
    }

    pub(crate) fn zip<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let iterables = args.at(0);
        if iterables.as_object().is_none() {
            return Err(a.throw(ErrorKind::Type, "Iterator.zip called on non-object"));
        }
        let (mode, wanted) = Self::options(a, args.at(1))?;
        let input = a.get_iterator(iterables)?;
        let mut open: Vec<Option<IterRecord<'scope>>> = Vec::new();
        loop {
            let next = a.iterator_step(input);
            let Some(item) = Self::or_close(a, &open, next)? else { break };
            let it = Helpers::flattenable(a, item, false);
            let it = match it {
                Ok(it) => it,
                Err(e) => {
                    let all = core::iter::once(input).chain(open.iter().copied().flatten()).collect::<Vec<_>>();
                    return Err(Self::close_all(a, all.into_iter(), Err(e)).err().unwrap_or(Error::Terminated));
                }
            };
            open.push(Some(it));
        }
        let mut padding = Vec::new();
        if mode == JointMode::Longest {
            if wanted != Value::Undefined {
                let source = a.get_iterator(wanted);
                let source = Self::or_close(a, &open, source)?;
                let mut ended = false;
                while padding.len() < open.len() {
                    let next = a.iterator_step(source);
                    match Self::or_close(a, &open, next)? {
                        Some(v) => padding.push(v),
                        None => {
                            ended = true;
                            break;
                        }
                    }
                }
                if !ended {
                    let closed = a.iterator_close(source.iterator);
                    Self::or_close(a, &open, closed)?;
                }
            }
            padding.resize(open.len(), Value::Undefined);
        }
        Ok(Self::make(a, Joint::Zip { mode, open, padding, keys: None }))
    }

    pub(crate) fn zip_keyed<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let Some(iterables) = args.at(0).as_object() else {
            return Err(a.throw(ErrorKind::Type, "Iterator.zipKeyed called on non-object"));
        };
        let (mode, wanted) = Self::options(a, args.at(1))?;
        let mut open: Vec<Option<IterRecord<'scope>>> = Vec::new();
        let mut keys: Vec<PropertyKey<'scope>> = Vec::new();
        for key in a.own_property_keys(iterables)? {
            let of_key = Self::keyed(a, iterables, key.key());
            let Some(it) = Self::or_close(a, &open, of_key)? else { continue };
            keys.push(key);
            open.push(Some(it));
        }
        let mut padding = Vec::new();
        if mode == JointMode::Longest {
            for key in &keys {
                let v = if wanted == Value::Undefined { Ok(wanted) } else { a.get_key(wanted, key.key(), wanted) };
                padding.push(Self::or_close(a, &open, v)?);
            }
        }
        let keys = keys.into_iter().map(Value::from).collect();
        Ok(Self::make(a, Joint::Zip { mode, open, padding, keys: Some(keys) }))
    }

    fn keyed<'scope>(a: &mut Scope<'scope, '_>, from: JsObject<'scope>, key: Key<'_, 'scope>) -> Result<Option<IterRecord<'scope>>, Error> {
        if a.get_own_property(from, key)?.is_none_or(|p| !p.enumerable) {
            return Ok(None);
        }
        let v = a.get_key(from.into(), key, from.into())?;
        if v == Value::Undefined { Ok(None) } else { Helpers::flattenable(a, v, false).map(Some) }
    }

    /// The iterator as it is, which runs until it is put back.
    fn taken<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>) -> Result<JointIterator<'scope>, Error> {
        let mut data = o.borrow_mut(a.mc);
        let ObjectKind::JointIterator(joint) = &mut data.kind else {
            return Err(a.throw(ErrorKind::Type, "Iterator Helper method called on an incompatible receiver"));
        };
        if joint.state == HelperState::Running {
            return Err(a.throw(ErrorKind::Type, "Generator is already running"));
        }
        Ok(core::mem::replace(&mut **joint, JointIterator::over(HelperState::Running)))
    }

    fn put_back<'scope>(a: &Scope<'scope, '_>, o: JsObject<'scope>, joint: JointIterator<'scope>) {
        if let ObjectKind::JointIterator(place) = &mut o.borrow_mut(a.mc).kind {
            **place = joint;
        }
    }

    pub(crate) fn next<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        let mut joint = Self::taken(a, o)?;
        if joint.state == HelperState::Done {
            Self::put_back(a, o, joint);
            return Ok(a.iter_result(Value::Undefined, true).into());
        }
        let r = match &mut joint.how {
            Joint::Concat { rest, inner } => Self::concat_step(a, rest, inner),
            Joint::Zip { mode, open, padding, keys } => match Self::zip_step(a, *mode, open, padding) {
                Ok(Some(items)) => Self::together(a, keys.as_deref(), items).map(Some),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            },
        };
        joint.state = if matches!(r, Ok(Some(_))) { HelperState::Suspended } else { HelperState::Done };
        Self::put_back(a, o, joint);
        let (value, done) = r?.map_or((Value::Undefined, true), |v| (v, false));
        Ok(a.iter_result(value, done).into())
    }

    /// What one step gives: an array, or an object with these keys.
    fn together<'scope>(a: &mut Scope<'scope, '_>, keys: Option<&[Value<'scope>]>, items: Vec<Value<'scope>>) -> Result<Value<'scope>, Error> {
        let Some(keys) = keys else { return Ok(a.array(items).into()) };
        let out = a.object();
        out.set_proto(a.mc, None);
        for (&k, v) in keys.iter().zip(items) {
            let key = a.to_property_key(k)?;
            a.create_data_property_or_throw(out, key.key(), v)?;
        }
        Ok(out.into())
    }

    fn concat_step<'scope>(a: &mut Scope<'scope, '_>, rest: &mut Vec<(Value<'scope>, Value<'scope>)>, inner: &mut Option<IterRecord<'scope>>) -> Result<Option<Value<'scope>>, Error> {
        loop {
            if let Some(it) = *inner {
                if let Some(v) = a.iterator_step(it)? {
                    return Ok(Some(v));
                }
                *inner = None;
            }
            let Some((method, item)) = rest.pop() else { return Ok(None) };
            let iterator = a.call(method, item, &[])?;
            if iterator.as_object().is_none() {
                return Err(a.throw(ErrorKind::Type, "Result of the Symbol.iterator method is not an object"));
            }
            *inner = Some(IterRecord { iterator, next: a.get_named(iterator, "next")? });
        }
    }

    fn zip_step<'scope>(a: &mut Scope<'scope, '_>, mode: JointMode, open: &mut [Option<IterRecord<'scope>>], padding: &[Value<'scope>]) -> Result<Option<Vec<Value<'scope>>>, Error> {
        if open.is_empty() {
            return Ok(None);
        }
        let mut items = Vec::with_capacity(open.len());
        for i in 0..open.len() {
            let Some(it) = open[i] else {
                items.push(padding.at(i));
                continue;
            };
            let step = a.iterator_step(it);
            if !matches!(step, Ok(Some(_))) {
                open[i] = None;
            }
            match Self::or_close(a, open, step)? {
                Some(v) => items.push(v),
                None if mode == JointMode::Longest => {
                    if open.iter().all(Option::is_none) {
                        return Ok(None);
                    }
                    items.push(padding.at(i));
                }
                None if mode == JointMode::Strict => return Self::strict_end(a, open, i),
                None => return Self::close_all(a, open.iter().copied().flatten(), Ok(())).map(|()| None),
            }
        }
        Ok(Some(items))
    }

    /// One has ended: so must the others have.
    fn strict_end<'scope>(a: &mut Scope<'scope, '_>, open: &mut [Option<IterRecord<'scope>>], ended: usize) -> Result<Option<Vec<Value<'scope>>>, Error> {
        if ended == 0 {
            let mut all = true;
            for i in 1..open.len() {
                let Some(it) = open[i] else { continue };
                let more = Self::has_more(a, it);
                if !matches!(more, Ok(true)) {
                    open[i] = None;
                }
                if Self::or_close(a, open, more)? {
                    all = false;
                    break;
                }
            }
            if all {
                return Ok(None);
            }
        }
        let e = a.throw(ErrorKind::Type, "Iterators passed to Iterator.zip in 'strict' mode must have the same length");
        Self::or_close(a, open, Err(e))
    }

    /// A step that does not read the value.
    fn has_more<'scope>(a: &mut Scope<'scope, '_>, it: IterRecord<'scope>) -> Result<bool, Error> {
        if let Some(step) = a.builtin_step(it)? {
            return Ok(step.is_some());
        }
        let r = a.call(it.next, it.iterator, &[])?;
        if r.as_object().is_none() {
            let what = a.describe(r);
            return Err(a.throw(ErrorKind::Type, &alloc::format!("Iterator result {what} is not an object")));
        }
        let done = a.get_named(r, "done")?;
        Ok(!a.to_boolean(done))
    }

    pub(crate) fn finish<'scope>(a: &mut Scope<'scope, '_>, o: JsObject<'scope>) -> Result<Value<'scope>, Error> {
        let joint = Self::taken(a, o)?;
        // one that never ran is over before its iterators are closed, one that waits runs while they are
        let running = joint.state == HelperState::Suspended;
        if !running {
            Self::put_back(a, o, JointIterator::over(HelperState::Done));
            if joint.state == HelperState::Done {
                return Ok(a.iter_result(Value::Undefined, true).into());
            }
        }
        let open: Vec<IterRecord<'scope>> = match joint.how {
            Joint::Concat { inner, .. } => inner.into_iter().collect(),
            Joint::Zip { open, .. } => open.into_iter().flatten().collect(),
        };
        let ending = Self::close_all(a, open.into_iter(), Ok(()));
        if running {
            Self::put_back(a, o, JointIterator::over(HelperState::Done));
        }
        ending?;
        Ok(a.iter_result(Value::Undefined, true).into())
    }
}
