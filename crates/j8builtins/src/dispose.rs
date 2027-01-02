use j8framework::{Disposal, DisposeStack, Error, ErrorKind, JsObject, JsSymbol, ObjectKind, Property, Resource, Scope, Slot, Value};

use crate::task::{Flow, Steps, Task};
use crate::{Args, Installer};

/// `DisposableStack` and, with `ASYNC`, `AsyncDisposableStack` (ECMA-262 27.3, 27.4)
struct Stacks;

/// Disposing of an async one: its only state is the stack
struct Disposing;

impl Steps for Disposing {
    fn step<'scope>(a: &mut Scope<'scope, '_>, task: Task<'scope>, input: Result<Value<'scope>, Value<'scope>>) -> Result<Flow<'scope>, Error> {
        let Some(stack) = task.get(0).as_object() else { return Ok(Flow::Return(Value::Undefined)) };
        if let Err(reason) = input {
            a.dispose_failed(stack, reason);
        }
        Ok(a.dispose_next(stack)?.map_or(Flow::Return(Value::Undefined), |promise| Flow::Await(promise.into())))
    }
}

/// `AsyncIterator.prototype[Symbol.asyncDispose]`: its only state is the iterator
struct Returning;

impl Steps for Returning {
    fn step<'scope>(a: &mut Scope<'scope, '_>, task: Task<'scope>, input: Result<Value<'scope>, Value<'scope>>) -> Result<Flow<'scope>, Error> {
        input.map_err(|reason| a.throw_value(reason))?;
        let iterator = task.get(0);
        if iterator == Value::Undefined {
            return Ok(Flow::Return(Value::Undefined));
        }
        let f = Stacks::return_method(a, iterator)?;
        if f == Value::Undefined {
            return Ok(Flow::Return(Value::Undefined));
        }
        task.set(a, 0, Value::Undefined);
        Ok(Flow::Await(a.call(f, iterator, &[])?))
    }
}

impl Stacks {
    const NAMES: [&'static str; 2] = ["DisposableStack", "AsyncDisposableStack"];

    fn construct<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let new_target = a.new_target;
        if new_target == Value::Undefined {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("Constructor {} requires 'new'", Self::NAMES[usize::from(ASYNC)])));
        }
        Ok(a.create_from_ctor(new_target, |c| c.disposable_stack_protos[usize::from(ASYNC)], ObjectKind::DisposeStack(DisposeStack::new(ASYNC).into()))?.into())
    }

    fn this<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        match this.as_object() {
            Some(o) if matches!(&o.borrow().kind, ObjectKind::DisposeStack(s) if s.asynchronous == ASYNC) => Ok(o),
            _ => Err(a.throw(ErrorKind::Type, &alloc::format!("{} method called on an incompatible receiver", Self::NAMES[usize::from(ASYNC)]))),
        }
    }

    /// A stack that can still take resources.
    fn open<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<JsObject<'scope>, Error> {
        let o = Self::this::<ASYNC>(a, this)?;
        if a.with_dispose_stack(o, |s| s.disposed) {
            return Err(a.throw(ErrorKind::Reference, &alloc::format!("{} has already been disposed", Self::NAMES[usize::from(ASYNC)])));
        }
        Ok(o)
    }

    fn disposed<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this::<ASYNC>(a, this)?;
        Ok(a.with_dispose_stack(o, |s| s.disposed).into())
    }

    fn dispose<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::this::<false>(a, this)?;
        if !a.with_dispose_stack(o, |s| core::mem::replace(&mut s.disposed, true)) {
            a.dispose_next_safe(o)?;
        }
        Ok(Value::Undefined)
    }

    fn dispose_async<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let stack = match Self::this::<true>(a, this) {
            Ok(o) if a.with_dispose_stack(o, |s| core::mem::replace(&mut s.disposed, true)) => Value::Undefined,
            Ok(o) => o.into(),
            Err(Error::Exception) => {
                let promise = a.new_promise();
                let reason = a.take_exception();
                a.reject_promise(promise, reason);
                return Ok(promise.into());
            }
            Err(e) => return Err(e),
        };
        Task::start::<Disposing>(a, [stack])
    }

    fn use_<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::open::<ASYNC>(a, this)?;
        a.add_disposable(o, args.at(0), ASYNC)?;
        Ok(args.at(0))
    }

    fn push<'scope, const ASYNC: bool>(a: &Scope<'scope, '_>, this: Value<'scope>, value: Value<'scope>, method: Value<'scope>, adopted: bool) -> Result<(), Error> {
        let o = Self::open::<ASYNC>(a, this)?;
        if !a.is_callable(method) {
            return Err(a.throw(ErrorKind::Type, &alloc::format!("{} is not a function", a.describe(method))));
        }
        let how = if ASYNC { Disposal::Async } else { Disposal::Sync };
        a.with_dispose_stack(o, |s| s.resources.push(Resource { value, method, how, adopted }));
        Ok(())
    }

    fn adopt<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::push::<ASYNC>(a, this, args.at(0), args.at(1), true)?;
        Ok(args.at(0))
    }

    fn defer<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::push::<ASYNC>(a, this, Value::Undefined, args.at(0), false)?;
        Ok(Value::Undefined)
    }

    fn move_<'scope, const ASYNC: bool>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let o = Self::open::<ASYNC>(a, this)?;
        let taken = a.dispose_stack(ASYNC);
        taken.set_proto(a.mc, Some(a.context.disposable_stack_protos[usize::from(ASYNC)]));
        let resources = a.with_dispose_stack(o, |s| {
            s.disposed = true;
            core::mem::take(&mut s.resources)
        });
        a.with_dispose_stack(taken, |s| s.resources = resources);
        Ok(taken.into())
    }

    fn return_method<'scope>(a: &mut Scope<'scope, '_>, iterator: Value<'scope>) -> Result<Value<'scope>, Error> {
        let f = a.get_named(iterator, "return")?;
        if f.is_nullish() {
            return Ok(Value::Undefined);
        }
        if a.is_callable(f) { Ok(f) } else { Err(a.throw(ErrorKind::Type, "The return method of the iterator is not a function")) }
    }

    fn dispose_iterator<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let f = Self::return_method(a, this)?;
        if f != Value::Undefined {
            a.call_safe(f, this, &[])?;
        }
        Ok(Value::Undefined)
    }

    fn dispose_async_iterator<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if this == Value::Undefined {
            let promise = a.new_promise();
            let reason = a.error(ErrorKind::Type, "[Symbol.asyncDispose] called on undefined");
            a.reject_promise(promise, reason.into());
            return Ok(promise.into());
        }
        Task::start::<Returning>(a, [this])
    }
}

impl<'scope> Installer<'_, 'scope> {
    fn stack<const ASYNC: bool>(&self, dispose: (&str, j8framework::NativeFn, JsSymbol<'scope>)) {
        let proto = self.context.disposable_stack_protos[usize::from(ASYNC)];
        self.constructor(Stacks::NAMES[usize::from(ASYNC)], Stacks::construct::<ASYNC>, proto, 0);
        self.method(proto, "use", Stacks::use_::<ASYNC>, 1);
        self.method(proto, "adopt", Stacks::adopt::<ASYNC>, 2);
        self.method(proto, "defer", Stacks::defer::<ASYNC>, 1);
        self.method(proto, "move", Stacks::move_::<ASYNC>, 0);
        self.getter(proto, "disposed", Stacks::disposed::<ASYNC>);
        let (name, f, symbol) = dispose;
        let f = self.context.named_native(self.mc, f, name, 0);
        self.set(proto, name, f.into());
        proto.borrow_mut(self.mc).define_symbol(symbol, Property::hidden(f.into()));
        let tag = Property { slot: Slot::Data(self.text(Stacks::NAMES[usize::from(ASYNC)])), enumerable: false, writable: false, configurable: true };
        proto.borrow_mut(self.mc).define_symbol(self.context.symbols.to_string_tag, tag);
    }

    pub(crate) fn disposables(&self) {
        let r = self.context;
        self.stack::<false>(("dispose", Stacks::dispose, r.symbols.dispose));
        self.stack::<true>(("disposeAsync", Stacks::dispose_async, r.symbols.async_dispose));
        r.symbol_method(self.mc, r.iterator_proto, r.symbols.dispose, Stacks::dispose_iterator, 0);
        r.symbol_method(self.mc, r.async_iterator_proto, r.symbols.async_dispose, Stacks::dispose_async_iterator, 0);
    }
}
