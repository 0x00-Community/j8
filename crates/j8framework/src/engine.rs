use alloc::format;
use alloc::string::String;

use crate::Error;

#[derive(Clone, Copy, Debug)]
pub struct Source<'s> {
    pub text: &'s str,
    pub file: &'s str,
}

impl Source<'_> {
    pub fn at(&self, offset: u32) -> String {
        let before = &self.text[..(offset as usize).min(self.text.len())];
        let line = before.matches('\n').count() + 1;
        let col = before.rfind('\n').map_or(before.len(), |i| before.len() - i - 1) + 1;
        format!("{}:{line}:{col}", self.file)
    }

    pub fn unsupported(&self, offset: u32, what: &str) -> Error {
        Error::Unsupported(format!("{}: {what}", self.at(offset)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptKind {
    Classic,
    Shared,
    Module,
    /// A host's entry module: a self-contained module (no static imports) that is evaluated synchronously and whose
    /// default export is then called with the realm's host object (`Scope::host_object`). Its record is private:
    /// no specifier resolves to it. The call's result is treated like a module's evaluation promise.
    Entry,
}
