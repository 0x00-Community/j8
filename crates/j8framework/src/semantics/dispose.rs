//! Explicit resource management (ECMA-262 9.5).

use alloc::boxed::Box;

use crate::{Disposal, DisposeStack, Error, ErrorKind, JsObject, ObjectData, ObjectKind, Property, Resource, Scope, Value};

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
            let symbols = self.context.agent.symbols;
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
                e.remove(self.mc, "message");
                e.define(self.mc, "error", Property::hidden(reason));
                e.define(self.mc, "suppressed", Property::hidden(suppressed));
                e.into()
            }
        };
        self.with_dispose_stack(stack, |s| s.thrown = Some(thrown));
    }

    /// `DisposeResources`, up to where it awaits: gives the promise to wait for, or None at the end. A promise that is rejected goes to
    /// [`Self::dispose_failed`]; then this is called again.
    pub fn dispose_next(&mut self, stack: JsObject<'scope>) -> Result<Option<JsObject<'scope>>, Error> {
        self.dispose_next_in(stack, false)
    }

    /// [`Self::dispose_next`] for a caller that uses nothing it had once this returns: values may have moved.
    pub fn dispose_next_safe(&mut self, stack: JsObject<'scope>) -> Result<Option<JsObject<'scope>>, Error> {
        self.dispose_next_in(stack, true)
    }

    fn dispose_next_in(&mut self, stack: JsObject<'scope>, safe: bool) -> Result<Option<JsObject<'scope>>, Error> {
        let mut held: [Value<'scope>; 1] = [stack.into()];
        loop {
            let Some(stack) = held[0].as_object() else { unreachable!("held as an object") };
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
            let called = self.reenter(safe, &mut held, |a| if adopted { a.call(method, Value::Undefined, &[value]) } else { a.call(method, value, &[]) });
            let Some(stack) = held[0].as_object() else { unreachable!("held as an object") };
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
