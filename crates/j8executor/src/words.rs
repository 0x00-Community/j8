//! What messages say of the code that failed: the expression that was called, iterated or taken apart, as it is written.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use j8bytecode::SourcePosition;
use j8compiler::{Wanted, Worded, wording};
use j8framework::{Error, ErrorKind, ModuleKind, Scope, Value};

use crate::{Executor, FuncId, Loaded};

/// The stack that reading code again can take.
const ROOM: usize = 512 << 10;
const KEPT: usize = 64;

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
        self.module_index(loaded.base).is_some_and(|m| a.modules()[m as usize].kind == ModuleKind::Entry)
    }

    /// How the code that runs words what its instruction is about.
    fn worded(&self, a: &Scope<'_, '_>, wanted: Wanted) -> Option<Worded> {
        let (_, frame) = self.frames().next()?;
        let loaded: &Loaded = unsafe { frame.loaded.0.get() };
        let at = loaded.prepared().insns.get(frame.insn)?.start;
        let SourcePosition { offset, source } = loaded.func.bytecode.position_at(at)?;
        let pattern = source & SourcePosition::PATTERN != 0;
        if pattern != (wanted == Wanted::TakenApart) || (pattern && offset != at) || self.keeps_source(a, loaded) || !a.has_stack(ROOM) {
            return None;
        }
        if let Some(k) = self.kept_words.0.borrow().iter().find(|k| k.code == loaded.id && k.at == at && k.wanted == wanted) {
            return k.words.clone();
        }
        let script = loaded.script()?.whole();
        let module = self.module_index(loaded.base).is_some();
        let words = wording(script, loaded.func.source.clone(), source & !SourcePosition::PATTERN, wanted, module);
        let mut kept = self.kept_words.0.borrow_mut();
        if kept.len() == KEPT {
            kept.clear();
        }
        kept.push(KeptWords { code: loaded.id, at, wanted, words: words.clone() });
        words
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

    pub(crate) fn not_iterated(&self, a: &Scope<'_, '_>) -> Option<String> {
        let Worded { text, returned, .. } = self.worded(a, Wanted::Iterated)?;
        let text = text?;
        Some(if returned { format!("{text} is not a function or its return value is not iterable") } else { format!("{text} is not iterable") })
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
        let text = text.unwrap_or_else(|| what.clone());
        Some(match key {
            Some(key) => format!("Cannot destructure property '{key}' of '{text}' as it is {what}."),
            None => format!("Cannot destructure '{text}' as it is {what}."),
        })
    }
}
