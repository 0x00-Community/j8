use alloc::vec::Vec;

use j8framework::{Error, JsObject, ObjectKind, Reaction, Scope, Value};

use crate::Args;

/// What an algorithm of the standard that awaits does next.
pub(crate) enum Flow<'scope> {
    Await(Value<'scope>),
    Return(Value<'scope>),
}

/// The steps of such an algorithm. `input` is Ok at first; after that, how what it awaited was settled.
pub(crate) trait Steps {
    fn step<'scope>(a: &mut Scope<'scope, '_>, task: Task<'scope>, input: Result<Value<'scope>, Value<'scope>>) -> Result<Flow<'scope>, Error>;
}

/// One that runs: its state is in the slots of a function that script never gets.
#[derive(Clone, Copy)]
pub(crate) struct Task<'scope>(JsObject<'scope>);

const PROMISE: usize = 0;
const FULFILLED: usize = 1;
const REJECTED: usize = 2;
const STATE: usize = 3;

impl<'scope> Task<'scope> {
    /// Runs `S` until it first awaits, and gives the promise for what it returns.
    pub(crate) fn start<S: Steps>(a: &mut Scope<'scope, '_>, state: impl IntoIterator<Item = Value<'scope>>) -> Result<Value<'scope>, Error> {
        let promise = a.new_promise();
        let mut slots = alloc::vec![promise.into(), Value::Undefined, Value::Undefined];
        slots.extend(state);
        let task = Task(a.context.native_closure(a.mc, settled::<S, false>, slots, false));
        let reaction = |f: j8framework::ClosureFn| a.context.native_closure(a.mc, f, alloc::vec![task.0.into()], false).into();
        task.put(a, FULFILLED, reaction(settled::<S, false>));
        task.put(a, REJECTED, reaction(settled::<S, true>));
        task.run::<S>(a, Ok(Value::Undefined))?;
        Ok(promise.into())
    }

    fn slot(f: JsObject<'scope>, i: usize) -> Value<'scope> {
        match &f.borrow().kind {
            ObjectKind::NativeClosure(c) => c.slots.get(i).copied().unwrap_or_default(),
            _ => Value::Undefined,
        }
    }

    fn put(self, a: &Scope<'scope, '_>, i: usize, v: Value<'scope>) {
        if let ObjectKind::NativeClosure(c) = &mut self.0.borrow_mut(a.mc).kind {
            c.slots[i] = v;
        }
    }

    pub(crate) fn get(self, i: usize) -> Value<'scope> {
        Self::slot(self.0, STATE + i)
    }

    pub(crate) fn set(self, a: &Scope<'scope, '_>, i: usize, v: impl Into<Value<'scope>>) {
        self.put(a, STATE + i, v.into());
    }

    fn run<S: Steps>(self, a: &mut Scope<'scope, '_>, mut input: Result<Value<'scope>, Value<'scope>>) -> Result<(), Error> {
        let promise = Self::slot(self.0, PROMISE).as_object().expect("the promise of a task");
        loop {
            match S::step(a, self, input) {
                Ok(Flow::Return(v)) => return a.resolve_promise(promise, v),
                Err(Error::Exception) => {
                    let reason = a.take_exception();
                    a.reject_promise(promise, reason);
                    return Ok(());
                }
                Err(e) => return Err(e),
                Ok(Flow::Await(v)) => match a.promise_resolve(v) {
                    Ok(p) => {
                        a.perform_then(p, Reaction::Then { on_fulfilled: Self::slot(self.0, FULFILLED), on_rejected: Self::slot(self.0, REJECTED), capability: None });
                        return Ok(());
                    }
                    Err(Error::Exception) => input = Err(a.take_exception()),
                    Err(e) => return Err(e),
                },
            }
        }
    }
}

fn settled<'scope, S: Steps, const THROWN: bool>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    if let Some(task) = Task::slot(f, 0).as_object() {
        Task(task).run::<S>(a, if THROWN { Err(args.at(0)) } else { Ok(args.at(0)) })?;
    }
    Ok(Value::Undefined)
}

/// `Array.fromAsync`
pub(crate) struct FromAsync;

mod at {
    pub const WAITS_FOR: usize = 0;
    pub const TARGET: usize = 1;
    pub const ITEMS: usize = 2;
    pub const MAPPER: usize = 3;
    pub const THIS_ARG: usize = 4;
    /// The iterator, or undefined for something that only has a length
    pub const ITERATOR: usize = 5;
    pub const NEXT: usize = 6;
    pub const INDEX: usize = 7;
    pub const LENGTH: usize = 8;
    pub const ERROR: usize = 9;
    pub const SIZE: usize = 10;
}

mod waits_for {
    pub const NOTHING: f64 = 0.0;
    pub const NEXT: f64 = 1.0;
    pub const VALUE: f64 = 2.0;
    pub const MAPPED: f64 = 3.0;
    pub const CLOSED: f64 = 4.0;
}

const MAX_LENGTH: f64 = 9_007_199_254_740_991.0;

impl FromAsync {
    pub(crate) fn call<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let mut state = [Value::Undefined; at::SIZE];
        state[at::WAITS_FOR] = waits_for::NOTHING.into();
        state[at::TARGET] = this;
        state[at::ITEMS] = args.at(0);
        state[at::MAPPER] = args.at(1);
        state[at::THIS_ARG] = args.at(2);
        state[at::INDEX] = 0.0.into();
        Task::start::<Self>(a, state)
    }

    fn start<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>) -> Result<Flow<'scope>, Error> {
        let (items, mapper, this) = (t.get(at::ITEMS), t.get(at::MAPPER), t.get(at::TARGET));
        if mapper != Value::Undefined && !a.is_callable(mapper) {
            return Err(a.throw(j8framework::ErrorKind::Type, &alloc::format!("{} is not a function", a.describe(mapper))));
        }
        let symbols = a.context.agent.symbols;
        let of_items = |a: &mut Scope<'scope, '_>, symbol| if items.is_nullish() { Ok(Value::Undefined) } else { a.method_of(items, symbol) };
        let using_async = of_items(a, symbols.async_iterator)?;
        let using = if using_async == Value::Undefined { of_items(a, symbols.iterator)? } else { using_async };
        let construct = |a: &mut Scope<'scope, '_>, len: Option<f64>| match (a.is_constructor(this), len) {
            (true, len) => a.construct(this, &len.map(Value::from).into_iter().collect::<Vec<_>>(), this),
            (false, len) => crate::array::Arrays::create(a, len.unwrap_or(0.0), None).map(Value::from),
        };
        if using == Value::Undefined {
            let like = a.to_object(items)?;
            let len = a.length_of_array_like(like.into())?;
            t.set(a, at::ITEMS, like);
            t.set(a, at::LENGTH, len);
            let target = construct(a, Some(len))?;
            t.set(a, at::TARGET, target);
            return Self::advance(a, t);
        }
        let iterator = a.call(using, items, &[])?;
        if iterator.as_object().is_none() {
            return Err(a.throw(j8framework::ErrorKind::Type, "The result of the iterator method is not an object"));
        }
        let mut record = j8framework::IterRecord { iterator, next: a.get_named(iterator, "next")? };
        if using_async == Value::Undefined {
            record = a.async_from_sync_iterator(record)?;
        }
        t.set(a, at::ITERATOR, record.iterator);
        t.set(a, at::NEXT, record.next);
        let target = construct(a, None)?;
        t.set(a, at::TARGET, target);
        Self::advance(a, t)
    }

    fn index(t: Task<'_>) -> f64 {
        t.get(at::INDEX).as_number().unwrap_or_default()
    }

    /// Asks for the next element.
    fn advance<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>) -> Result<Flow<'scope>, Error> {
        let (iterator, index) = (t.get(at::ITERATOR), Self::index(t));
        if iterator != Value::Undefined {
            if index >= MAX_LENGTH {
                let e = a.throw(j8framework::ErrorKind::Type, "Array.fromAsync: too many elements");
                return Self::close(a, t, e);
            }
            t.set(a, at::WAITS_FOR, waits_for::NEXT);
            return Ok(Flow::Await(a.call(t.get(at::NEXT), iterator, &[])?));
        }
        if t.get(at::LENGTH).as_number().is_some_and(|len| index < len) {
            t.set(a, at::WAITS_FOR, waits_for::VALUE);
            return Ok(Flow::Await(a.get_index(t.get(at::ITEMS), index)?));
        }
        Self::finish(a, t)
    }

    fn finish<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>) -> Result<Flow<'scope>, Error> {
        a.set_named(t.get(at::TARGET), "length", Self::index(t).into())?;
        Ok(Flow::Return(t.get(at::TARGET)))
    }

    fn value<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>, v: Value<'scope>) -> Result<Flow<'scope>, Error> {
        if t.get(at::MAPPER) == Value::Undefined {
            return Self::store(a, t, v);
        }
        t.set(a, at::WAITS_FOR, waits_for::MAPPED);
        match a.call(t.get(at::MAPPER), t.get(at::THIS_ARG), &[v, t.get(at::INDEX)]) {
            Ok(v) => Ok(Flow::Await(v)),
            Err(e) => Self::close(a, t, e),
        }
    }

    fn store<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>, v: Value<'scope>) -> Result<Flow<'scope>, Error> {
        let target = a.to_object(t.get(at::TARGET))?;
        match a.create_index(target, Self::index(t), v) {
            Ok(()) => {
                t.set(a, at::INDEX, Self::index(t) + 1.0);
                Self::advance(a, t)
            }
            Err(e) => Self::close(a, t, e),
        }
    }

    /// Tells the iterator that nothing more is wanted of it, waits for its answer, and then fails with `e`.
    fn close<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>, e: Error) -> Result<Flow<'scope>, Error> {
        let iterator = t.get(at::ITERATOR);
        if iterator == Value::Undefined || !matches!(e, Error::Exception) {
            return Err(e);
        }
        let reason = a.take_exception();
        t.set(a, at::ERROR, reason);
        t.set(a, at::WAITS_FOR, waits_for::CLOSED);
        let answer = match a.get_named(iterator, "return") {
            Ok(f) if f.is_nullish() => None,
            Ok(f) => Some(a.call(f, iterator, &[])),
            Err(e) => Some(Err(e)),
        };
        match answer {
            Some(Ok(v)) => Ok(Flow::Await(v)),
            Some(Err(e)) if !matches!(e, Error::Exception) => Err(e),
            _ => {
                a.take_exception();
                Err(a.throw_value(reason))
            }
        }
    }
}

impl Steps for FromAsync {
    fn step<'scope>(a: &mut Scope<'scope, '_>, t: Task<'scope>, input: Result<Value<'scope>, Value<'scope>>) -> Result<Flow<'scope>, Error> {
        let state = t.get(at::WAITS_FOR).as_number().unwrap_or_default();
        if state == waits_for::CLOSED {
            return Err(a.throw_value(t.get(at::ERROR)));
        }
        let v = match input {
            Ok(v) => v,
            Err(reason) => {
                let e = a.throw_value(reason);
                return if state == waits_for::MAPPED { Self::close(a, t, e) } else { Err(e) };
            }
        };
        match state {
            waits_for::NEXT => {
                if v.as_object().is_none() {
                    return Err(a.throw(j8framework::ErrorKind::Type, &alloc::format!("Iterator result {} is not an object", a.describe(v))));
                }
                let done = a.get_named(v, "done")?;
                if a.to_boolean(done) {
                    return Self::finish(a, t);
                }
                let v = a.get_named(v, "value")?;
                Self::value(a, t, v)
            }
            waits_for::VALUE => Self::value(a, t, v),
            waits_for::MAPPED => Self::store(a, t, v),
            _ => Self::start(a, t),
        }
    }
}
