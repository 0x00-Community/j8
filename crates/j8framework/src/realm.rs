use core::cell::RefCell;

use crate::context::{Context, Intrinsics, NO_REALM};
use crate::{ContextBrand, Mutation, Scope, ScopeGlobal, ScopeLocal};

/// The realms registered in an isolate, by number. A realm stays registered (and alive) until
/// [`Scope::forget_realm`]; afterwards its functions run in their caller's realm.
#[derive(Default)]
pub struct Realms<'i> {
    held: RefCell<alloc::vec::Vec<Option<ScopeGlobal<'i, ContextBrand>>>>,
    hook: core::cell::Cell<Option<fn(u64)>>,
}

impl<'i> Realms<'i> {
    pub(crate) fn next_id(&self) -> u32 {
        u32::try_from(self.held.borrow().len()).ok().filter(|&id| id != NO_REALM).expect("fewer than 2^32 - 1 realms in an isolate")
    }

    pub(crate) fn register<'scope>(&self, mc: &Mutation<'scope>, id: u32, cx: ScopeLocal<'scope, Context<'scope>>) {
        let mut held = self.held.borrow_mut();
        let at = id as usize;
        if held.len() <= at {
            held.resize_with(at + 1, || None);
        }
        held[at] = Some(mc.stash::<ContextBrand>(cx));
    }

    fn get<'scope>(&self, mc: &Mutation<'scope>, id: u32) -> Option<ScopeLocal<'scope, Context<'scope>>> {
        let held = self.held.borrow();
        held.get(id as usize)?.as_ref().map(|g| mc.fetch(g))
    }

    fn forget(&self, id: u32) -> Option<ScopeGlobal<'i, ContextBrand>> {
        self.held.borrow_mut().get_mut(id as usize).and_then(Option::take)
    }

    fn len(&self) -> usize {
        self.held.borrow().iter().filter(|r| r.is_some()).count()
    }
}

/// The realm to go back to after running something in another one. A registered realm is found again by number, so
/// a collection that moves contexts in the meantime does no harm; an unregistered one is held as a root.
pub struct Outer<'i> {
    realm: u32,
    held: Option<ScopeGlobal<'i, ContextBrand>>,
}

impl<'scope> Scope<'scope, '_> {
    /// The running realm's number in its isolate ([`NO_REALM`] for a context made with `Context::create`)
    #[inline]
    pub fn realm(&self) -> u32 {
        self.context.realm
    }

    /// How many realms the isolate holds
    pub fn realm_count(&self) -> usize {
        self.realms.len()
    }

    /// A registered realm by number
    pub fn realm_context(&self, realm: u32) -> Option<ScopeLocal<'scope, Context<'scope>>> {
        if realm == NO_REALM {
            return None;
        }
        self.realms.get(self.mc, realm)
    }

    /// A new realm in the running realm's agent: its own global object and intrinsics (installed by `intrinsics`),
    /// sharing the job queue, the well-known symbols and the `Symbol.for` registry. It is registered until
    /// [`Scope::forget_realm`]; run code in it with [`Scope::enter_realm`].
    pub fn create_realm(&mut self, intrinsics: &dyn Intrinsics) -> ScopeLocal<'scope, Context<'scope>> {
        let id = self.realms.next_id();
        let cx = Context::create_in(self.mc, intrinsics, id, Some(self.context.agent));
        self.realms.register(self.mc, id, cx);
        cx
    }

    /// Drop the isolate's hold on a realm. Its objects live on while referenced; calling one of its functions after
    /// this runs it in the caller's realm.
    pub fn forget_realm(&mut self, realm: u32) {
        drop(self.realms.forget(realm));
    }

    /// GetFunctionRealm (ECMA-262 §7.3.24): the realm a function object belongs to; the running realm for one that
    /// carries none
    pub fn function_realm(&mut self, f: crate::JsObject<'scope>) -> Result<u32, crate::Error> {
        let mut at = f;
        loop {
            let next = match &at.borrow().kind {
                crate::ObjectKind::Native(n) => return Ok(self.known_realm(n.realm)),
                crate::ObjectKind::NativeClosure(n) => return Ok(self.known_realm(n.realm)),
                crate::ObjectKind::Function(c) => {
                    let invoke = self.invoke;
                    return Ok(self.known_realm(invoke.closure_realm(c)));
                }
                crate::ObjectKind::Bound(b) => b.target.as_object(),
                crate::ObjectKind::Proxy(p) => match (p.handler, p.target) {
                    (Some(_), Some(target)) => Some(target),
                    _ => return Err(self.throw(crate::ErrorKind::Type, "Cannot perform operation on a revoked proxy")),
                },
                _ => None,
            };
            match next {
                Some(o) => at = o,
                None => return Ok(self.context.realm),
            }
        }
    }

    /// The realm of the `depth`-th running JavaScript frame counted from the innermost (0): with 1, from a native,
    /// the realm of the code that called the script function calling the native — what an embedder needs for the
    /// HTML "incumbent" settings object, as in `window.postMessage`'s `event.source`
    pub fn frame_realm(&self, depth: usize) -> Option<u32> {
        let invoke = self.invoke;
        invoke.frame_realm(self, depth).map(|realm| self.known_realm(realm))
    }

    fn known_realm(&self, realm: u32) -> u32 {
        if realm == NO_REALM { self.context.realm } else { realm }
    }

    /// The embedder's word for the running realm (0 until set)
    #[inline]
    pub fn realm_host(&self) -> u64 {
        self.context.host.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_realm_host(&self, host: u64) {
        self.context.host.store(host, core::sync::atomic::Ordering::Relaxed);
    }

    /// Run `f` with `cx` as the running realm, then go back
    pub fn enter_realm<R>(&mut self, cx: ScopeLocal<'scope, Context<'scope>>, f: impl FnOnce(&mut Self) -> R) -> R {
        if ScopeLocal::ptr_eq(cx, self.context) {
            return f(self);
        }
        let outer = self.leave_for(cx);
        let r = f(self);
        self.come_back(outer);
        r
    }

    /// Run `f` in the registered realm `realm`; in the running one when `realm` is [`NO_REALM`], already running, or
    /// no longer registered
    #[inline]
    pub fn in_realm<R>(&mut self, realm: u32, f: impl FnOnce(&mut Self) -> R) -> R {
        if realm == NO_REALM || realm == self.context.realm {
            return f(self);
        }
        match self.realm_context(realm) {
            Some(cx) => self.enter_realm(cx, f),
            None => f(self),
        }
    }

    /// Switch to `cx`, returning how to come back ([`Scope::come_back`])
    pub fn leave_for(&mut self, cx: ScopeLocal<'scope, Context<'scope>>) -> Outer<'static> {
        let realm = self.context.realm;
        let held = (realm == NO_REALM || self.realms.get(self.mc, realm).is_none_or(|known| !ScopeLocal::ptr_eq(known, self.context))).then(|| self.mc.stash::<ContextBrand>(self.context));
        self.set_context(cx);
        Outer { realm, held }
    }

    /// Make `cx` the running context, telling the realm hook ([`Scope::set_realm_hook`]) when the realm changes
    #[inline]
    pub fn set_context(&mut self, cx: ScopeLocal<'scope, Context<'scope>>) {
        let changed = !ScopeLocal::ptr_eq(cx, self.context);
        self.context = cx;
        if changed && let Some(hook) = self.realms.hook.get() {
            hook(cx.host.load(core::sync::atomic::Ordering::Relaxed));
        }
    }

    /// Have `hook` called with the embedder's word ([`Scope::realm_host`]) of the realm that starts running each time
    /// the running realm changes, so an embedder can keep per-realm state of its own in step
    pub fn set_realm_hook(&self, hook: Option<fn(u64)>) {
        self.realms.hook.set(hook);
    }

    pub fn come_back(&mut self, outer: Outer<'_>) {
        let Outer { realm, held } = outer;
        let back = match held {
            Some(held) => Some(self.mc.fetch(&held)),
            None => self.realms.get(self.mc, realm),
        };
        if let Some(cx) = back {
            self.set_context(cx);
        }
    }

    /// Make `realm` the running one if it is registered and not running yet (the executor calls this when the code
    /// it runs belongs to another realm). Returns whether it switched.
    #[inline]
    pub fn switch_realm(&mut self, realm: u32) -> bool {
        if realm == NO_REALM || realm == self.context.realm {
            return false;
        }
        self.switch_realm_slow(realm)
    }

    #[inline(never)]
    fn switch_realm_slow(&mut self, realm: u32) -> bool {
        match self.realms.get(self.mc, realm) {
            Some(cx) => {
                self.set_context(cx);
                true
            }
            None => false,
        }
    }
}
