use core::cell::RefCell;

use crate::context::{Context, Intrinsics, NO_REALM};
use crate::{ContextBrand, Mutation, Scope, ScopeGlobal, ScopeLocal, Weak};

/// How the isolate holds a realm: as a root until [`Scope::forget_realm`], weakly after that, so a forgotten realm
/// lives on (and its functions keep running in it) while its global object, its functions or running code reach it,
/// and is collected once nothing does
enum Hold<'i> {
    Root(ScopeGlobal<'i, ContextBrand>),
    Weak(Weak<'i, ContextBrand>),
}

/// The realms registered in an isolate, by number. Numbers are never reused: compiled code names its realm by number.
#[derive(Default)]
pub struct Realms<'i> {
    held: RefCell<alloc::vec::Vec<Option<Hold<'i>>>>,
    hook: core::cell::Cell<Option<fn(u64)>>,
    /// A realm was forgotten since the last full collection
    disposed: core::cell::Cell<bool>,
}

impl Realms<'_> {
    pub(crate) fn next_id(&self) -> u32 {
        u32::try_from(self.held.borrow().len()).ok().filter(|&id| id != NO_REALM).expect("fewer than 2^32 - 1 realms in an isolate")
    }

    pub(crate) fn register<'scope>(&self, mc: &Mutation<'scope>, id: u32, cx: ScopeLocal<'scope, Context<'scope>>) {
        let mut held = self.held.borrow_mut();
        let at = id as usize;
        if held.len() <= at {
            held.resize_with(at + 1, || None);
        }
        held[at] = Some(Hold::Root(mc.stash::<ContextBrand>(cx)));
    }

    fn get<'scope>(&self, mc: &Mutation<'scope>, id: u32) -> Option<ScopeLocal<'scope, Context<'scope>>> {
        let mut held = self.held.borrow_mut();
        let slot = held.get_mut(id as usize)?;
        let found = match slot.as_ref()? {
            Hold::Root(g) => Some(mc.fetch(g)),
            Hold::Weak(w) => mc.upgrade(w),
        };
        if found.is_none() {
            *slot = None;
        }
        found
    }

    fn rooted(&self, id: u32) -> bool {
        matches!(self.held.borrow().get(id as usize), Some(Some(Hold::Root(_))))
    }

    fn forget(&self, mc: &Mutation<'_>, id: u32) {
        let mut held = self.held.borrow_mut();
        let Some(slot) = held.get_mut(id as usize) else { return };
        if let Some(Hold::Root(g)) = slot {
            let weak = mc.weak::<ContextBrand>(mc.fetch(g));
            *slot = Some(Hold::Weak(weak));
            self.disposed.set(true);
        }
    }

    /// Whether a realm was forgotten since the last full collection, which this one is to be (clears it)
    pub(crate) fn disposed(&self) -> bool {
        self.disposed.replace(false)
    }

    fn len(&self) -> usize {
        self.held
            .borrow()
            .iter()
            .filter(|r| match r {
                Some(Hold::Root(_)) => true,
                Some(Hold::Weak(w)) => !w.is_cleared(),
                None => false,
            })
            .count()
    }
}

/// The realm to go back to after running something in another one. A realm the isolate roots is found again by
/// number, so a collection that moves contexts in the meantime does no harm; any other (unregistered or forgotten) is
/// held as a root until then.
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

    /// The running realm and its agent, for code loaded in it
    #[inline]
    pub fn code_realm(&self) -> crate::CodeRealm {
        crate::CodeRealm { realm: self.context.realm, agent: self.context.agent.first_realm }
    }

    /// How many realms of the isolate are alive: the registered ones and the forgotten ones not collected yet
    pub fn realm_count(&self) -> usize {
        self.realms.len()
    }

    /// Whether the isolate holds `realm` as a root (it is registered and not forgotten)
    pub fn realm_rooted(&self, realm: u32) -> bool {
        realm != NO_REALM && self.realms.rooted(realm)
    }

    /// A realm by number: a registered one, or a forgotten one that is still alive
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

    /// Whether a realm was forgotten since this was last asked, and so whether the collection about to run should be a
    /// full one: a forgotten realm's objects have mostly lived long enough to be old, which only a full collection frees
    /// (as V8's `ContextDisposedNotification` tells its heuristics)
    pub fn take_realm_disposed(&self) -> bool {
        self.realms.disposed()
    }

    /// Stop holding a realm as a root. It stays alive, and its functions keep running in it, while its global object,
    /// a function made by its code or code running in it reaches it; once nothing does, a collection frees it.
    /// A native function made in it ([`Context::native`]) does not keep it alive: called after the realm is gone,
    /// it runs in its caller's realm.
    pub fn forget_realm(&mut self, realm: u32) {
        if realm != NO_REALM {
            self.realms.forget(self.mc, realm);
        }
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

    /// Run `f` in the realm `realm`; in the running one when `realm` is [`NO_REALM`], already running, or no longer
    /// alive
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
        let held = (!self.realm_rooted(realm) || self.realms.get(self.mc, realm).is_none_or(|known| !ScopeLocal::ptr_eq(known, self.context))).then(|| self.mc.stash::<ContextBrand>(self.context));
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
