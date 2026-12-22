//! Functions: closures, natives, bound functions and the code they run.

use super::env::JsEnv;
use super::object::JsObject;
use crate::Collect;
use crate::{Error, FuncId, Scope, SmallStr, Value};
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Forward {
    #[default]
    No,
    Call,
    Apply,
}

impl Native {
    pub fn function(f: NativeFn) -> Self {
        Self { f, constructor: false, forward: Forward::No }
    }

    pub fn constructor(f: NativeFn) -> Self {
        Self { f, constructor: true, forward: Forward::No }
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
}

impl fmt::Debug for NativeClosure<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeClosure").field("slots", &self.slots.len()).finish()
    }
}
