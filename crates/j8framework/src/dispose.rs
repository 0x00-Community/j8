//! Explicit resource management (ECMA-262 9.5): what the disposable stacks hold, and how they are disposed of.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::{Collect, Error, ErrorKind, JsObject, ObjectData, ObjectKind, Property, Scope, Value};

/// How a resource is disposed of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum Disposal {
    /// Calls the method on the value
    Sync,
    /// Calls it, and waits for what it returns
    Async,
    /// `await using` of a value that only has `Symbol.dispose`: calls it, and waits for nothing
    SyncAwaited,
    /// `await using x = null`: only waits
    Nothing,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Resource<'scope> {
    pub value: Value<'scope>,
    pub method: Value<'scope>,
    pub how: Disposal,
    /// The value is an argument of the method instead of its receiver (`adopt`)
    #[collect(require_static)]
    pub adopted: bool,
}

/// `DisposeCapability` (ECMA-262 9.5), and how far disposing of it is.
#[expect(clippy::struct_excessive_bools, reason = "independent facts of the standard's algorithm")]
#[derive(Debug, Default, Collect)]
#[collect(no_drop)]
pub struct DisposeStack<'scope> {
    pub resources: Vec<Resource<'scope>>,
    #[collect(require_static)]
    pub asynchronous: bool,
    #[collect(require_static)]
    pub disposed: bool,
    pub(crate) thrown: Option<Value<'scope>>,
    #[collect(require_static)]
    pub(crate) needs_await: bool,
    #[collect(require_static)]
    pub(crate) has_awaited: bool,
}

impl DisposeStack<'_> {
    pub fn new(asynchronous: bool) -> Self {
        Self { asynchronous, ..Self::default() }
    }
}

impl<'scope> Scope<'scope, '_> {
    pub fn dispose_stack(&self, asynchronous: bool) -> JsObject<'scope> {
        ObjectData { kind: ObjectKind::DisposeStack(Box::new(DisposeStack::new(asynchronous))), ..ObjectData::default() }.alloc(self.mc)
    }

    pub fn with_dispose_stack<R>(&self, stack: JsObject<'scope>, f: impl FnOnce(&mut DisposeStack<'scope>) -> R) -> R {
        match &mut stack.borrow_mut(self.mc).kind {
            ObjectKind::DisposeStack(stack) => f(stack),
            _ => unreachable!("a dispose stack"),
        }
    }

    /// `AddDisposableResource` without a method: `v` is disposed of by its own.
    pub fn add_disposable(&mut self, stack: JsObject<'scope>, v: Value<'scope>, asynchronous: bool) -> Result<(), Error> {
        let mut resource = Resource { value: v, method: Value::Undefined, how: Disposal::Nothing, adopted: false };
        if v.is_nullish() {
            if !asynchronous {
                return Ok(());
            }
        } else {
            if v.as_object().is_none() {
                return Err(self.throw(ErrorKind::Type, &alloc::format!("{} is not disposable: it is not an object", self.describe(v))));
            }
            let symbols = self.context.symbols;
            if asynchronous {
                resource.method = self.method_of(v, symbols.async_dispose)?;
                resource.how = Disposal::Async;
            }
            if resource.method == Value::Undefined {
                resource.method = self.method_of(v, symbols.dispose)?;
                resource.how = if asynchronous { Disposal::SyncAwaited } else { Disposal::Sync };
            }
            if resource.method == Value::Undefined {
                let symbol = if asynchronous { "Symbol.asyncDispose" } else { "Symbol.dispose" };
                return Err(self.throw(ErrorKind::Type, &alloc::format!("{} is not disposable: it has no {symbol} method", self.describe(v))));
            }
        }
        self.with_dispose_stack(stack, |s| s.resources.push(resource));
        Ok(())
    }

    /// Something threw `reason` while `stack` had to be disposed of: it goes on, and throws that at its end.
    pub fn dispose_failed(&mut self, stack: JsObject<'scope>, reason: Value<'scope>) {
        let thrown = match self.with_dispose_stack(stack, |s| s.thrown.take()) {
            None => reason,
            Some(suppressed) => {
                let e = self.error(ErrorKind::Suppressed, "");
                let fields = e.borrow_mut(self.mc);
                fields.remove("message");
                fields.define("error", Property::hidden(reason));
                fields.define("suppressed", Property::hidden(suppressed));
                drop(fields);
                e.into()
            }
        };
        self.with_dispose_stack(stack, |s| s.thrown = Some(thrown));
    }

    /// `DisposeResources`, up to where it awaits: gives the promise to wait for, or None at the end. A promise that is rejected goes to
    /// [`Self::dispose_failed`]; then this is called again.
    pub fn dispose_next(&mut self, stack: JsObject<'scope>) -> Result<Option<JsObject<'scope>>, Error> {
        loop {
            let (next, waits) = self.with_dispose_stack(stack, |s| {
                let waits = s.needs_await && !s.has_awaited && s.resources.last().is_none_or(|r| r.how == Disposal::Sync);
                if waits {
                    s.needs_await = false;
                    return (None, true);
                }
                (s.resources.pop(), false)
            });
            if waits {
                return self.promise_resolve(Value::Undefined).map(Some);
            }
            let Some(Resource { value, method, how, adopted }) = next else {
                return match self.with_dispose_stack(stack, |s| s.thrown.take()) {
                    Some(reason) => Err(self.throw_value(reason)),
                    None => Ok(None),
                };
            };
            if how == Disposal::Nothing {
                self.with_dispose_stack(stack, |s| s.needs_await = true);
                continue;
            }
            let called = if adopted { self.call(method, Value::Undefined, &[value]) } else { self.call(method, value, &[]) };
            let promise = match (called, how) {
                (Ok(_), Disposal::Sync) => continue,
                (Ok(v), Disposal::Async) => self.promise_resolve(v),
                (Ok(_), _) => self.promise_resolve(Value::Undefined),
                (Err(Error::Exception), Disposal::SyncAwaited) => {
                    let promise = self.new_promise();
                    let reason = self.take_exception();
                    self.reject_promise(promise, reason);
                    Ok(promise)
                }
                (Err(e), _) => Err(e),
            };
            match promise {
                Ok(promise) => {
                    self.with_dispose_stack(stack, |s| s.has_awaited = true);
                    return Ok(Some(promise));
                }
                Err(Error::Exception) => {
                    let reason = self.take_exception();
                    self.dispose_failed(stack, reason);
                }
                Err(e) => return Err(e),
            }
        }
    }
}
