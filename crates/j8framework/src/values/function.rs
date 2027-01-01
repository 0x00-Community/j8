//! Functions: closures, natives, bound functions and the code they run.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Collect;
use crate::{Error, FuncId, JsStr, JsString, Lazy, Mutation, ObjectKind, Scope, Slot, SmallStr, Value};
use alloc::vec::Vec;
use core::fmt;

pub type NativeFn = for<'scope, 'x> fn(&mut Scope<'scope, 'x>, Value<'scope>, &[Value<'scope>]) -> Result<Value<'scope>, Error>;

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct Closure<'scope> {
    pub func: FuncId,
    pub env: Option<JsEnv<'scope>>,
    pub code: Option<Code>,
}

impl<'scope> Closure<'scope> {
    pub fn new(func: FuncId, env: Option<JsEnv<'scope>>) -> Self {
        Self { func, env, code: None }
    }
}

#[derive(Debug)]
pub struct FunctionInfo {
    /// The function's name as a property name, see [`crate::JsStr::name`]
    pub name: SmallStr,
    pub length: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code(usize);

impl Code {
    pub fn new(handle: crate::Handle<'_, impl crate::Trace>) -> Self {
        Self(handle.id())
    }

    pub fn id(self) -> usize {
        self.0
    }

    pub unsafe fn from_id(id: usize) -> Self {
        Self(id)
    }

    fn erased<'scope>(self) -> crate::Handle<'scope, crate::Erased> {
        unsafe { paragc::Handle::from_id(self.0) }
    }

    #[inline]
    pub unsafe fn info<'e>(self) -> &'e FunctionInfo {
        unsafe { self.get() }
    }

    #[inline]
    pub unsafe fn get<'e, T>(self) -> &'e T {
        unsafe { &*self.erased().get().as_ptr().cast::<T>() }
    }
}

unsafe impl crate::Trace for Code {
    fn trace(&self, t: &mut crate::Tracer<'_>) {
        self.erased().trace(t);
    }

    fn relocate(&mut self, t: &mut crate::Tracer<'_>) {
        self.trace(t);
    }
}

#[derive(Clone, Copy, Collect)]
#[collect(require_static)]
pub struct Native {
    pub f: NativeFn,
    pub constructor: bool,
    pub forward: Forward,
    /// The realm it runs in ([`crate::NO_REALM`]: its caller's). It does not keep that realm alive.
    pub realm: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Forward {
    #[default]
    No,
    Call,
    Apply,
    /// `Reflect.apply`, which is given what to call
    ReflectApply,
}

impl Native {
    pub fn function(f: NativeFn) -> Self {
        Self { f, constructor: false, forward: Forward::No, realm: crate::NO_REALM }
    }

    pub fn constructor(f: NativeFn) -> Self {
        Self { f, constructor: true, forward: Forward::No, realm: crate::NO_REALM }
    }

    #[must_use]
    pub fn of_realm(self, realm: u32) -> Self {
        Self { realm, ..self }
    }
}

impl fmt::Debug for Native {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Native")
    }
}

const _: () = assert!(core::mem::offset_of!(Native, f) == 0);

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct Bound<'scope> {
    pub target: Value<'scope>,
    pub this: Value<'scope>,
    pub args: Vec<Value<'scope>>,
    pub name: BoundName<'scope>,
}

/// The name of a bound function, made when it is read: made at once, the names of functions bound over and over would take the square of their number.
#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct BoundName<'scope> {
    of: Option<JsString<'scope>>,
    binds: usize,
}

impl<'scope> BoundName<'scope> {
    const PREFIX: &'static str = "bound ";

    /// For a function bound to one of this name.
    pub fn new(of: Option<JsString<'scope>>) -> Self {
        Self { of, binds: 1 }
    }

    /// For a function bound to `target`, when that is a bound one whose name nobody read or changed.
    pub fn unread(target: JsObject<'scope>) -> Option<Self> {
        let (_, p) = target.props().lookup("name")?;
        let Slot::Data(v) = p.slot else { return None };
        match &target.borrow().kind {
            ObjectKind::Bound(b) if v.as_lazy() == Some(Lazy::BoundName) => Some(Self { binds: b.name.binds + 1, ..b.name }),
            _ => None,
        }
    }

    pub(crate) fn text(self, mc: &Mutation<'scope>) -> JsString<'scope> {
        let mut text = Self::PREFIX.repeat(self.binds);
        text.push_str(self.of.as_deref().map_or("", JsStr::name));
        JsStr::named_by(mc, &text)
    }
}

pub type ClosureFn = for<'scope, 'x> fn(&mut Scope<'scope, 'x>, JsObject<'scope>, Value<'scope>, &[Value<'scope>]) -> Result<Value<'scope>, Error>;

#[derive(Collect)]
#[collect(no_drop)]
pub struct NativeClosure<'scope> {
    #[collect(require_static)]
    pub f: ClosureFn,
    pub slots: Vec<Value<'scope>>,
    #[collect(require_static)]
    pub constructor: bool,
    /// As [`Native::realm`].
    #[collect(require_static)]
    pub realm: u32,
}

impl fmt::Debug for NativeClosure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeClosure").field("slots", &self.slots.len()).finish()
    }
}
