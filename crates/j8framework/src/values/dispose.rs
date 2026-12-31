//! What `using` and the disposable stacks hold.

use alloc::vec::Vec;

use crate::{Collect, Value};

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
