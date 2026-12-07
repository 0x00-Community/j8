use alloc::string::String;
use alloc::vec::Vec;

use mliruno::context::Context;
use mliruno::format::{dialect, Dialects, ParseError, SsaCfg};
use mliruno::pass::{Canonicalize, CommonSubexpressionElimination, PassCx, PassError, PassManager};

use crate::stencil::{StencilEmit, Stencils};

/// A backend's complaint about the IR it was given.
#[derive(Clone, Debug)]
pub struct Error(pub String);

pub struct MachineCode {
    pub name: String,
    pub bytes: Vec<u8>,
    pub relocs: Vec<(usize, String)>,
}

pub trait Backend: Sync {
    fn emit(&self, ssa: &SsaCfg<'_>) -> Result<Vec<MachineCode>, Error>;
}

#[derive(Clone, Debug)]
pub enum CompileError {
    Backend(String),
}

impl From<Error> for CompileError {
    fn from(e: Error) -> Self {
        CompileError::Backend(e.0)
    }
}

impl From<ParseError> for CompileError {
    fn from(e: ParseError) -> Self {
        CompileError::Backend(alloc::format!("parse: {e}"))
    }
}

impl From<PassError> for CompileError {
    fn from(e: PassError) -> Self {
        CompileError::Backend(alloc::format!("pass: {e}"))
    }
}

pub struct Compiler {
    dialects: Dialects,
    ctx: Context,
    pipeline: PassManager,
}

impl Default for Compiler {
    fn default() -> Self {
        let mut dialects = Dialects::new();
        dialects.add(dialect!(Builtin));
        dialects.add(dialect!(Llvm));
        let mut ctx = Context::new();
        dialects.declare_traits(&mut ctx);
        let per_func = PassManager::new().add(Canonicalize::new()).add(CommonSubexpressionElimination::new());
        let pipeline = PassManager::on("builtin.module").nest("llvm.func", per_func);
        Self { dialects, ctx, pipeline }
    }
}

impl Compiler {
    /// Parses `mlir` (a `module` of `llvm.func`s) and runs `builtin.module(llvm.func(canonicalize, cse))`.
    fn prepare<'s>(&'s self, mlir: &'s str) -> Result<SsaCfg<'s>, CompileError> {
        let mut ssa = self.dialects.parse(&self.ctx, mlir, &moremath::ThreadSingle)?;
        self.pipeline.run(PassCx::new(&self.ctx, &self.dialects), &mut ssa, &moremath::ThreadSingle)?;
        Ok(ssa)
    }

    pub fn emit(&self, mlir: &str, backend: &dyn Backend) -> Result<Vec<MachineCode>, CompileError> {
        let ssa = self.prepare(mlir)?;
        Ok(backend.emit(&ssa)?)
    }

    pub(crate) fn stencils(&self, templates: &str, emit: &dyn StencilEmit) -> Result<Stencils, CompileError> {
        let ssa = self.prepare(templates)?;
        Ok(Stencils::new(emit.stencils(&ssa)?))
    }
}
