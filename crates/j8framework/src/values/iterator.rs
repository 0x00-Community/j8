//! The state of built-in iterators and iterator helpers.

use super::primitive::JsString;
use crate::Collect;
use crate::Value;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum IterKind {
    Values,
    Keys,
    Entries,
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub enum IteratorState<'scope> {
    Array { target: Option<Value<'scope>>, index: usize, kind: IterKind },
    String { s: JsString<'scope>, pos: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum HelperKind {
    Map,
    Filter,
    Take,
    Drop,
    FlatMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum HelperState {
    Start,
    Suspended,
    Running,
    Done,
}

#[derive(Clone, Copy, Debug, Collect)]
#[collect(no_drop)]
pub struct IteratorHelper<'scope> {
    pub kind: HelperKind,
    pub state: HelperState,
    pub underlying: crate::IterRecord<'scope>,
    pub f: Value<'scope>,
    pub remaining: f64,
    pub counter: f64,
    pub inner: Option<crate::IterRecord<'scope>>,
}

impl HelperKind {
    /// The method of `Iterator.prototype` that makes one.
    pub fn name(self) -> &'static str {
        match self {
            Self::Map => "map",
            Self::Filter => "filter",
            Self::Take => "take",
            Self::Drop => "drop",
            Self::FlatMap => "flatMap",
        }
    }
}

/// What [`JointIterator`] does when one of several iterators ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum JointMode {
    Shortest,
    Longest,
    Strict,
}

/// An iterator over several others: one after the other, or all at once.
#[derive(Debug, Collect)]
#[collect(no_drop)]
pub struct JointIterator<'scope> {
    pub state: HelperState,
    pub how: Joint<'scope>,
}

impl JointIterator<'_> {
    /// One with nothing to come.
    pub fn over(state: HelperState) -> Self {
        Self { state, how: Joint::Concat { rest: Vec::new(), inner: None } }
    }
}

#[derive(Debug, Collect)]
#[collect(no_drop)]
pub enum Joint<'scope> {
    /// `Iterator.concat`: what is still to come as pairs of a method and its receiver, the last one first.
    Concat { rest: Vec<(Value<'scope>, Value<'scope>)>, inner: Option<crate::IterRecord<'scope>> },
    /// `Iterator.zip` and `Iterator.zipKeyed`. One that has ended is none; `padding` is empty but for the longest mode, `keys` is none
    /// for results that are arrays.
    Zip { mode: JointMode, open: Vec<Option<crate::IterRecord<'scope>>>, padding: Vec<Value<'scope>>, keys: Option<Vec<Value<'scope>>> },
}
