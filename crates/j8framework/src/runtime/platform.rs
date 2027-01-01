use alloc::boxed::Box;
use core::time::Duration;

use crate::Pool;

pub type Settle = Box<dyn for<'scope, 'x> FnOnce(&mut crate::Scope<'scope, 'x>) -> Result<crate::Value<'scope>, crate::Error> + Send>;

pub struct AsyncJob<'i> {
    pub resolve: crate::ScopeGlobal<'i, crate::ValueBrand>,
    pub reject: crate::ScopeGlobal<'i, crate::ValueBrand>,
    pub future: core::pin::Pin<Box<dyn core::future::Future<Output = Settle> + Send>>,
    pub keep_alive: bool,
    /// The realm that spawned it, where it is settled: [`crate::Scope::spawn`] notes it.
    pub realm: u32,
}

impl<'i> AsyncJob<'i> {
    pub fn new(
        resolve: crate::ScopeGlobal<'i, crate::ValueBrand>,
        reject: crate::ScopeGlobal<'i, crate::ValueBrand>,
        future: core::pin::Pin<Box<dyn core::future::Future<Output = Settle> + Send>>,
    ) -> Self {
        Self { resolve, reject, future, keep_alive: true, realm: crate::NO_REALM }
    }

    #[must_use]
    pub fn unref(self) -> Self {
        Self { keep_alive: false, ..self }
    }
}

pub enum TimerRequest<'i> {
    Arm { id: u64, due: Duration, keep_alive: bool, resolve: crate::ScopeGlobal<'i, crate::ValueBrand> },
    Cancel(u64),
}

#[derive(Default)]
pub struct Timers<'i> {
    next: core::sync::atomic::AtomicU64,
    requests: j8lockfree::Fifo<TimerRequest<'i>>,
}

impl<'i> Timers<'i> {
    pub fn arm(&self, due: Duration, keep_alive: bool, resolve: crate::ScopeGlobal<'i, crate::ValueBrand>) -> u64 {
        let id = self.next.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.requests.push(TimerRequest::Arm { id, due, keep_alive, resolve });
        id
    }

    pub fn cancel(&self, id: u64) {
        self.requests.push(TimerRequest::Cancel(id));
    }

    pub fn take(&self) -> alloc::vec::Vec<TimerRequest<'i>> {
        core::iter::from_fn(|| self.requests.pop()).collect()
    }
}

/// An opaque host fingerprint for source bytes and the mode used to load them.
pub type ModuleFingerprint = [u8; 32];

/// The current realm's lookup for a previously transformed module.
pub type ModuleLookup<'a> = dyn Fn(&str, &ModuleFingerprint) -> Option<u32> + 'a;

/// The current realm's lookup, by path, for a module that a typed load of the same type gave before.
pub type TypedModuleLookup<'a> = dyn Fn(&str) -> Option<u32> + 'a;

pub enum ModuleLoad {
    Source {
        path: alloc::string::String,
        text: alloc::string::String,
        fingerprint: Option<ModuleFingerprint>,
    },
    /// Reuse the ID returned by the most recent lookup in this load request.
    Cached(u32),
    /// A module with no source: it has the given export names, and `Platform::host_module` gives each one's value
    /// once, when the module is created. Nothing it exports is read from script.
    Host {
        path: alloc::string::String,
        exports: alloc::vec::Vec<alloc::string::String>,
    },
    /// A JSON module (`with { type: "json" }`): its `default` is what `text` stands for.
    Json {
        path: alloc::string::String,
        text: alloc::string::String,
    },
    /// A text module (`with { type: "text" }`): its `default` is `text`.
    Text {
        path: alloc::string::String,
        text: alloc::string::String,
    },
}

impl From<(alloc::string::String, alloc::string::String)> for ModuleLoad {
    fn from((path, text): (alloc::string::String, alloc::string::String)) -> Self {
        Self::Source { path, text, fingerprint: None }
    }
}

pub trait Platform: Sync + Pool {
    fn now(&self) -> Duration;

    fn wall_clock(&self) -> Duration {
        Duration::ZERO
    }

    fn load_module(&self, scope: &mut crate::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(alloc::string::String, alloc::string::String), crate::Error> {
        Err(scope.module_not_found(referrer, specifier))
    }

    /// Resolve and validate the request as usual. A host may consult `cached` before
    /// transforming freshly read bytes if its fingerprint covers all transform inputs.
    /// A cached response must echo that lookup's successful result for this request.
    /// An ID from an earlier request or a lookup followed by a miss is invalid.
    /// When `cached` misses, falling back to `ModuleLoad::Source` still reuses an already
    /// loaded module at the same canonical path in the current realm (ES module map semantics)
    /// rather than replacing it.
    fn load_module_with_cache(&self, scope: &mut crate::Scope<'_, '_>, referrer: &str, specifier: &str, _cached: &ModuleLookup<'_>) -> Result<ModuleLoad, crate::Error> {
        self.load_module(scope, referrer, specifier).map(ModuleLoad::from)
    }

    /// Load a module that is imported `with { type: … }`. `ModuleLoad::Json` and `ModuleLoad::Text` are beside the
    /// modules without a type, so their path is the plain one. `ModuleLoad::Host` is for the types of a host's own;
    /// its path has to differ from the one the same specifier has without a type, or with another one.
    /// `cached` tells whether the realm has the module of a path already, which `ModuleLoad::Cached` answers with, so
    /// that nothing is read twice.
    fn load_typed_module(&self, scope: &mut crate::Scope<'_, '_>, referrer: &str, specifier: &str, module_type: &str, _cached: &TypedModuleLookup<'_>) -> Result<ModuleLoad, crate::Error> {
        let _ = referrer;
        Err(scope.module_type_unknown(specifier, module_type))
    }

    /// The value of export `name` of the module that a load answered with `ModuleLoad::Host`.
    fn host_module<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, path: &str, name: &str) -> Result<crate::Value<'scope>, crate::Error> {
        let _ = name;
        Err(scope.module_not_found("", path))
    }

    /// Fill `import.meta` of the module of `path`, when it first asks for it. `meta` is an object without a prototype.
    fn import_meta<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, path: &str, meta: crate::JsObject<'scope>) -> Result<(), crate::Error> {
        let url = scope.string(path);
        scope.set_named(meta.into(), "url", url.into())
    }

    fn locale(&self) -> Option<alloc::string::String> {
        None
    }

    fn time_zone(&self) -> Option<alloc::string::String> {
        None
    }

    fn print(&self, line: &str);

    fn unhandled_rejection<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, promise: crate::JsObject<'scope>, reason: crate::Value<'scope>) {
        let _ = (scope, promise, reason);
    }

    /// A rejected promise that had no handler got one (the "handle" operation of HTML's HostPromiseRejectionTracker). It is
    /// called for every such promise, also one not yet passed to `unhandled_rejection`: a host that reports late handling
    /// (Node's `rejectionHandled`, the Web's `rejectionhandled`) keeps the promises it reported and looks this one up.
    fn rejection_handled<'scope>(&self, scope: &mut crate::Scope<'scope, '_>, promise: crate::JsObject<'scope>) {
        let _ = (scope, promise);
    }
}
