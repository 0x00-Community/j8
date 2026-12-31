//! The machine code there is, and where that is that a call of a function enters, by the function's id.

use alloc::string::String;
use alloc::vec::Vec;

use j8framework::FuncId;
use jellygas::{Code, Compiled, Context, Left};

/// The machine code there is, made with the first.
#[derive(Default)]
pub struct Installed {
    code: Option<Code>,
    bytes: usize,
}

impl Installed {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn place(&mut self, made: Compiled) -> Result<u64, String> {
        let code = match &mut self.code {
            Some(code) => code,
            none => none.insert(Code::new()?),
        };
        self.bytes += made.bytes().len();
        Ok(code.install(made)? as usize as u64)
    }

    /// Where the code with this first exit starts, which is never replaced under its name.
    pub fn start(&self, first: u64) -> Option<u64> {
        self.code.as_ref()?.start(first).map(|p| p as usize as u64)
    }

    /// The exit the machine code that runs with `cx` has left by last.
    pub fn left<T>(&self, cx: &Context<T>) -> Option<Left<'_>> {
        self.code.as_ref()?.left(cx)
    }
}

/// Only the thread of the isolate reads and writes it. A function's code is in place and can run before it is entered here, and what is
/// entered here is taken out before the code is left for good; code that something still runs stays where it is, as no code is ever freed.
#[derive(Default)]
pub struct Entries {
    /// The address of the code, with the bits below; 0 while a call has to ask the interpreter.
    table: Vec<usize>,
}

#[derive(Clone, Copy)]
pub struct Target {
    pub code: usize,
    /// The function finds the global object for an undefined receiver, and an object for a primitive one.
    pub wraps_this: bool,
    /// The function has more parameters than its code takes: it finds `undefined` in the others, so that only a call that leaves them out can enter it.
    pub has_more: bool,
}

impl Entries {
    /// Code starts at a multiple of 16.
    const WRAPS_THIS: usize = 1;
    const HAS_MORE: usize = 2;

    pub fn get(&self, f: FuncId) -> Option<Target> {
        let word = self.table.get(f.0 as usize).copied().filter(|&w| w != 0)?;
        Some(Target { code: word & !(Self::WRAPS_THIS | Self::HAS_MORE), wraps_this: word & Self::WRAPS_THIS != 0, has_more: word & Self::HAS_MORE != 0 })
    }

    pub fn set(&mut self, f: FuncId, target: Target) {
        let i = f.0 as usize;
        if self.table.len() <= i {
            self.table.resize(i + 1, 0);
        }
        self.table[i] = target.code | if target.wraps_this { Self::WRAPS_THIS } else { 0 } | if target.has_more { Self::HAS_MORE } else { 0 };
    }

    /// What the table takes.
    pub fn bytes(&self) -> usize {
        self.table.capacity() * size_of::<usize>()
    }

    pub fn clear(&mut self, f: FuncId) {
        if let Some(word) = self.table.get_mut(f.0 as usize) {
            *word = 0;
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/entries.rs"]
mod tests;
