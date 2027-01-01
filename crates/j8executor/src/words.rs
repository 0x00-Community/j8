//! What messages say of the code that failed: the expression that was called, iterated or taken apart, as it is written.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use j8bytecode::SourcePosition;
use j8framework::{Error, ErrorKind, HiddenSurrogates, ModuleKind, Scope, Value};

use crate::compiler::{Wanted, Worded, wording};
use crate::{Executor, FuncId, Loaded, RunsAt};

/// The stack that reading code again can take.
const ROOM: usize = 512 << 10;
const KEPT: usize = 64;
/// What reading a byte of code again is worth in instructions: it is read up to three times.
const READ: usize = 4;

/// The last wordings, for code that fails again and again.
#[derive(Default)]
pub(crate) struct Kept(RefCell<Vec<KeptWords>>);

struct KeptWords {
    code: FuncId,
    at: u32,
    wanted: Wanted,
    words: Option<Worded>,
}

impl Executor<'_> {
    /// Whether the source of the code is the host's own and not to be shown.
    pub(crate) fn keeps_source(&self, a: &Scope<'_, '_>, loaded: &Loaded) -> bool {
        let host = |m: u32| a.realm_context(loaded.realm).is_none_or(|c| c.module_table().get(m as usize).is_none_or(|r| r.kind == ModuleKind::Entry));
        self.module_index(loaded.base).is_some_and(host)
    }

    /// How the code that runs words what its instruction is about.
    fn worded(&self, a: &Scope<'_, '_>, wanted: Wanted) -> Option<Worded> {
        let RunsAt { loaded, at, .. } = self.runs(0)?;
        let at = u32::try_from(at).ok()?;
        let SourcePosition { offset, source } = loaded.body().code.position_at(at)?;
        let pattern = source & SourcePosition::PATTERN != 0;
        if pattern != (wanted == Wanted::TakenApart) || (pattern && offset != at) || self.keeps_source(a, loaded) || !a.has_stack(ROOM) {
            return None;
        }
        if let Some(k) = self.kept_words.0.borrow().iter().find(|k| k.code == loaded.id && k.at == at && k.wanted == wanted) {
            return k.words.clone();
        }
        let script = loaded.script()?.whole();
        let module = self.module_index(loaded.base).is_some();
        let function = loaded.func.source.clone();
        // When the isolate is to stop this error is not seen by any code
        a.work(function.as_ref().map_or(script.len(), ExactSizeIterator::len).saturating_mul(READ)).ok()?;
        let words = wording(script, function, source & !SourcePosition::PATTERN, wanted, module);
        let mut kept = self.kept_words.0.borrow_mut();
        if kept.len() == KEPT {
            kept.clear();
        }
        kept.push(KeptWords { code: loaded.id, at, wanted, words: words.clone() });
        words
    }

    /// The error of machine code that calls `callee`, or constructs with it, which cannot be.
    pub fn jit_not_called<'scope>(&self, a: &Scope<'scope, '_>, callee: Value<'scope>, constructs: bool) -> Error {
        if constructs { self.not_constructed(a, callee, true) } else { self.not_called(a, callee, true) }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn not_called<'scope>(&self, a: &Scope<'scope, '_>, callee: Value<'scope>, here: bool) -> Error {
        match self.worded(a, Wanted::Called).filter(|_| here).and_then(|w| w.text) {
            Some(text) => a.throw(ErrorKind::Type, &format!("{text} is not a function")),
            None => a.not_callable(callee),
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn not_constructed<'scope>(&self, a: &Scope<'scope, '_>, callee: Value<'scope>, here: bool) -> Error {
        let text = self.worded(a, Wanted::Constructed).filter(|_| here).and_then(|w| w.text).unwrap_or_else(|| a.describe(callee));
        a.throw(ErrorKind::Type, &format!("{text} is not a constructor"))
    }

    /// The error of `super(…)` in `class` when the class extends `base`.
    #[cold]
    #[inline(never)]
    pub(crate) fn not_super<'scope>(&self, a: &Scope<'scope, '_>, base: Value<'scope>, class: &Loaded) -> Error {
        let base = match base.as_object().filter(|o| o.is_callable()) {
            Some(f) => f.get_own(a.mc, "name").and_then(|p| p.value()).and_then(Value::as_string).map_or_else(String::new, |s| String::from(&**s)),
            None => a.describe(base),
        };
        let of = match HiddenSurrogates::shown(&class.func.name) {
            name if name.is_empty() => "anonymous class".into(),
            name => name,
        };
        let base = if base.is_empty() { "null" } else { &base };
        a.throw(ErrorKind::Type, &format!("Super constructor {base} of {of} is not a constructor"))
    }

    pub(crate) fn not_iterated(&self, a: &Scope<'_, '_>) -> Option<String> {
        let Worded { text, returned, .. } = self.worded(a, Wanted::Iterated)?;
        let text = text?;
        Some(if returned { format!("{text} is not a function or its return value is not iterable") } else { format!("{text} is not iterable") })
    }

    /// The error of a call with `...v` last, `v` being null or undefined.
    #[cold]
    #[inline(never)]
    pub fn not_spread<'scope>(&self, a: &Scope<'scope, '_>, v: Value<'scope>) -> Error {
        let what = a.describe(v);
        let text = self.worded(a, Wanted::Spread).and_then(|w| w.text).unwrap_or_else(|| what.clone());
        a.throw(ErrorKind::Type, &format!("{text} is not iterable (cannot read property {what})"))
    }

    pub(crate) fn taken_apart_text<'scope>(&self, a: &Scope<'scope, '_>, value: Value<'scope>) -> String {
        self.not_taken_apart(a, value).unwrap_or_else(|| {
            let what = a.describe(value);
            format!("Cannot destructure '{what}' as it is {what}.")
        })
    }

    pub(crate) fn not_taken_apart<'scope>(&self, a: &Scope<'scope, '_>, value: Value<'scope>) -> Option<String> {
        let Worded { text, key, .. } = self.worded(a, Wanted::TakenApart)?;
        let what = a.describe(value);
        let text = text.unwrap_or_else(|| a.describe_typed(value));
        Some(match key {
            Some(key) => format!("Cannot destructure property '{key}' of '{text}' as it is {what}."),
            None => format!("Cannot destructure '{text}' as it is {what}."),
        })
    }
}
