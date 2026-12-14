//! The realms of an isolate (ECMA-262 §9.3): several can share one agent, and a function runs in the realm it was made in whoever calls it.

use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use super::context::{Context, Intrinsics};
use crate::{ContextBrand, Error, ErrorKind, JsObject, Mutation, ObjectKind, Scope, ScopeGlobal, ScopeLocal, Weak};

/// The realm of a native made without one: calling it never changes the running realm.
pub const NO_REALM: u32 = u32::MAX;

struct Known<'i> {
    context: Weak<'i, ContextBrand>,
    /// Holds a realm that code made, which no embedder does, until it is forgotten.
    root: Option<ScopeGlobal<'i, ContextBrand>>,
}

/// The realms of an isolate, by number. A number is never used again: natives and code name their realm by it.
#[derive(Default)]
pub(crate) struct Realms<'i> {
    known: RefCell<Vec<Known<'i>>>,
    hook: Cell<Option<fn(u64)>>,
    /// A realm was forgotten since the last full collection.
    forgotten: Cell<bool>,
}

impl Realms<'_> {
    /// Makes a context with the next number: of `like`'s agent, held here, or without one of an agent of its own, for the caller to hold.
    pub(crate) fn create<'scope>(&self, mc: &Mutation<'scope>, intrinsics: &dyn Intrinsics, like: Option<&Context<'scope>>) -> ScopeLocal<'scope, Context<'scope>> {
        let number = u32::try_from(self.known.borrow().len()).ok().filter(|&n| n != NO_REALM).expect("fewer than 2^32 - 1 realms in an isolate");
        let context = Context::create(mc, intrinsics, number, like.map(|c| c.agent));
        self.known.borrow_mut().push(Known { context: mc.weak::<ContextBrand>(context), root: like.map(|_| mc.stash::<ContextBrand>(context)) });
        context
    }

    fn get<'scope>(&self, mc: &Mutation<'scope>, realm: u32) -> Option<ScopeLocal<'scope, Context<'scope>>> {
        mc.upgrade(&self.known.borrow().get(realm as usize)?.context)
    }

    pub(crate) fn are_several(&self) -> bool {
        self.known.borrow().len() > 1
    }

    /// Whether the collection about to run should be a full one: what a forgotten realm leaves has mostly lived long enough to be old, and only a full
    /// collection frees that. Asking clears it.
    pub(crate) fn wants_full_collection(&self) -> bool {
        self.forgotten.take()
    }
}

impl<'scope> Scope<'scope, '_> {
    /// The running realm's number in its isolate.
    #[inline]
    pub fn realm(&self) -> u32 {
        self.context.realm
    }

    /// The realm of number `realm`, while it is alive.
    pub fn realm_context(&self, realm: u32) -> Option<ScopeLocal<'scope, Context<'scope>>> {
        self.realms.get(self.mc, realm)
    }

    /// The realm of number `realm`; the running one when that is [`NO_REALM`] or no longer alive.
    #[inline]
    pub fn realm_or_running(&self, realm: u32) -> ScopeLocal<'scope, Context<'scope>> {
        if self.is_foreign(realm) { self.realm_context(realm).unwrap_or(self.context) } else { self.context }
    }

    /// A new realm of the running realm's agent: a global object and intrinsics of its own (installed by `intrinsics`), the same job queue, well-known
    /// symbols and `Symbol.for` registry. Run code in it with [`Scope::enter_realm`].
    pub fn create_realm(&mut self, intrinsics: &dyn Intrinsics) -> ScopeLocal<'scope, Context<'scope>> {
        self.several_realms = true;
        self.realms.create(self.mc, intrinsics, Some(&self.context))
    }

    /// Stops holding a realm [`Scope::create_realm`] made. It lives on, and its functions run in it, while code of it can still run: while one of its
    /// functions, or a call in progress, is reachable. Its natives do not keep it: once it is gone they run in their caller's realm.
    pub fn forget_realm(&self, realm: u32) {
        if let Some(known) = self.realms.known.borrow_mut().get_mut(realm as usize)
            && known.root.take().is_some()
        {
            self.realms.forgotten.set(true);
        }
    }

    /// See `Realms::wants_full_collection`; for the executor.
    pub fn forgot_realm(&self) -> bool {
        self.realms.wants_full_collection()
    }

    /// `GetFunctionRealm` (ECMA-262 §7.3.24); the running realm for an object that has none.
    pub fn function_realm(&self, f: JsObject<'scope>) -> Result<u32, Error> {
        let mut at = f;
        let realm = loop {
            let next = match &at.borrow().kind {
                ObjectKind::Native(n) => break n.realm,
                ObjectKind::NativeClosure(n) => break n.realm,
                ObjectKind::Function(c) => break self.invoke.closure_realm(c),
                ObjectKind::Bound(b) => b.target.as_object(),
                ObjectKind::Proxy(p) if p.handler.is_none() => return Err(self.throw(ErrorKind::Type, "Cannot perform operation on a revoked proxy")),
                ObjectKind::Proxy(p) => p.target,
                _ => None,
            };
            match next {
                Some(o) => at = o,
                None => break NO_REALM,
            }
        };
        Ok(self.known_realm(realm))
    }

    /// The realm of the `depth`-th running JavaScript function, the innermost being 0. From a native, 1 is the realm of the code that called the function
    /// calling the native: what an embedder needs for HTML's incumbent settings object, as in `event.source` of `window.postMessage`.
    pub fn frame_realm(&self, depth: usize) -> Option<u32> {
        self.invoke.frame_realm(depth).map(|realm| self.known_realm(realm))
    }

    fn known_realm(&self, realm: u32) -> u32 {
        if realm == NO_REALM { self.realm() } else { realm }
    }

    /// The embedder's word for the running realm, 0 until set.
    pub fn realm_host(&self) -> u64 {
        self.context.host_word.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_realm_host(&self, word: u64) {
        self.context.host_word.store(word, core::sync::atomic::Ordering::Relaxed);
    }

    /// Has `hook` called with the embedder's word ([`Scope::realm_host`]) of the realm that goes on each time the running realm changes, so that an
    /// embedder can keep per-realm state of its own in step.
    pub fn set_realm_hook(&self, hook: Option<fn(u64)>) {
        self.realms.hook.set(hook);
    }

    /// Whether `realm` is another than the running one.
    #[inline]
    pub fn is_foreign(&self, realm: u32) -> bool {
        self.several_realms && realm != self.realm()
    }

    /// Runs `f` with `context` as the running realm, then goes back.
    pub fn enter_realm<R>(&mut self, context: ScopeLocal<'scope, Context<'scope>>, f: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.leave_for(context);
        let r = f(self);
        self.come_back(&outer);
        r
    }

    /// Runs `f` in the realm of number `realm`; in the running one when that is [`NO_REALM`] or no longer alive.
    #[inline]
    pub fn in_realm<R>(&mut self, realm: u32, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.is_foreign(realm) { self.in_other_realm(realm, f) } else { f(self) }
    }

    #[cold]
    #[inline(never)]
    fn in_other_realm<R>(&mut self, realm: u32, f: impl FnOnce(&mut Self) -> R) -> R {
        match self.realm_context(realm) {
            Some(context) => self.enter_realm(context, f),
            None => f(self),
        }
    }

    /// The realm left is held until [`Scope::come_back`]: a collection may move it, and nothing else may keep it.
    fn leave_for<'i>(&mut self, context: ScopeLocal<'scope, Context<'scope>>) -> ScopeGlobal<'i, ContextBrand> {
        let outer = self.mc.stash::<ContextBrand>(self.context);
        self.set_context(context);
        outer
    }

    fn come_back(&mut self, outer: &ScopeGlobal<'_, ContextBrand>) {
        self.set_context(self.mc.fetch(outer));
    }

    /// Makes `realm` the running one for good: for the executor, when the code it goes on with is of another realm.
    #[inline]
    pub fn switch_realm(&mut self, realm: u32) {
        if self.is_foreign(realm) {
            self.switch_to(realm);
        }
    }

    #[cold]
    #[inline(never)]
    fn switch_to(&mut self, realm: u32) {
        if let Some(context) = self.realm_context(realm) {
            self.set_context(context);
        }
    }

    pub fn set_context(&mut self, context: ScopeLocal<'scope, Context<'scope>>) {
        let changed = !ScopeLocal::ptr_eq(context, self.context);
        self.context = context;
        if changed && let Some(hook) = self.realms.hook.get() {
            hook(self.realm_host());
        }
    }
}
