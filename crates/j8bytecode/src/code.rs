//! Compiled functions: a function's code, and the unit of functions one source compiles to (Discussion #153,
//! topic 9).

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::{Constant, DebugTable, FunctionKind, HandlerEntry, Insn, ScopeInfo, SourcePosition};

/// How a register's word is read at a safepoint (3b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A boxed JS value; scanned.
    Value,
    /// A WebAssembly GC reference; scanned.
    Ref,
    /// An unboxed scalar; not scanned.
    Raw,
}

/// The registers that are not `Kind::Value` at one safepoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindMap {
    /// The safepoint's instruction index.
    pub pc: u32,
    pub kinds: Box<[(u16, Kind)]>,
}

/// The code of one function.
///
/// `handlers` and `positions` count instructions, not bytes. Feedback entries and safepoints are not stored: an
/// instruction has a feedback entry when its opcode declares a kind, and is a safepoint when its opcode says so.
#[derive(Clone, Debug, Default)]
pub struct Code {
    pub insns: Box<[Insn]>,
    pub constants: Vec<Constant>,
    pub handlers: Vec<HandlerEntry>,
    pub positions: Vec<SourcePosition>,
    pub debug: Option<Box<DebugTable>>,
    /// Declared parameters, not counting the callee (`r0`) and the receiver (`r1`).
    pub params: u16,
    /// The window size: callee, receiver, parameters, locals and temporaries.
    pub registers: u16,
    /// Safepoints where some register is not a boxed value, sorted by `pc`; a safepoint not listed has only values.
    pub kinds: Vec<KindMap>,
}

impl Code {
    /// The bytes of its tables.
    pub fn bytes(&self) -> usize {
        size_of_val(&*self.insns) + size_of_val(&*self.constants) + size_of_val(&*self.handlers) + size_of_val(&*self.positions) + size_of_val(&*self.kinds)
    }

    /// The kind of register `r` at the safepoint `pc`.
    pub fn kind(&self, pc: u32, r: u16) -> Kind {
        match self.kinds.binary_search_by_key(&pc, |m| m.pc) {
            Ok(i) => self.kinds[i].kinds.iter().find(|(x, _)| *x == r).map_or(Kind::Value, |&(_, k)| k),
            Err(_) => Kind::Value,
        }
    }

    /// The source position of the instruction `pc`; before the first one that has any, the position of that.
    pub fn position_at(&self, pc: u32) -> Option<SourcePosition> {
        let i = self.positions.partition_point(|p| p.offset <= pc);
        self.positions.get(i.saturating_sub(1)).copied()
    }

    /// The source position of what the call `pc` reads to call it.
    pub fn read_position_at(&self, pc: u32) -> Option<SourcePosition> {
        let i = self.positions.partition_point(|p| p.offset <= pc);
        let before = i.checked_sub(2).map(|i| self.positions[i]).filter(|p| p.offset == pc);
        before.or_else(|| self.position_at(pc))
    }

    /// The statement positions, for breakpoints and stepping.
    pub fn statements(&self) -> &[SourcePosition] {
        self.debug.as_ref().map_or(&[], |d| &d.statements)
    }

    /// The named locals live at the instruction `pc`.
    pub fn locals_at(&self, pc: u32) -> impl Iterator<Item = &crate::LocalVariable> {
        self.debug.iter().flat_map(|d| &d.locals).filter(move |l| (l.start..l.end).contains(&pc))
    }

    /// The innermost exception handler covering the instruction `pc`.
    pub fn handler_at(&self, pc: u32) -> Option<&HandlerEntry> {
        self.handlers.iter().filter(|h| h.start <= pc && pc < h.end).min_by_key(|h| h.end - h.start)
    }
}

/// A compiled JS function.
#[derive(Clone, Debug)]
pub struct Function {
    pub name: Box<str>,
    pub kind: FunctionKind,
    pub strict: bool,
    pub length: u16,
    pub scope: Option<ScopeInfo>,
    pub source: Option<core::ops::Range<u32>>,
    pub code: Code,
}

/// The functions of one script, module or eval; `Unit::MAIN` is the top level.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    pub functions: Vec<Function>,
}

impl Unit {
    pub const MAIN: u32 = 0;
}
