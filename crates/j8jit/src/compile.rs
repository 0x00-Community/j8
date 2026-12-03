use alloc::vec::Vec;

use mliruno::format::MlirOpt;
use mliruno::llvm::{StencilEmit, Stencils};
use mliruno::pass::{Body, Ctx, Interfaces, PassManager, Passes};

pub struct MachineCode {
    pub name: alloc::string::String,
    pub bytes: Vec<u8>,
    pub relocs: Vec<(usize, alloc::string::String)>,
}

pub trait Backend: Sync {
    fn emit(&self, body: &Body<'_>, root: mliruno::format::OpId) -> Result<Vec<MachineCode>, mliruno::format::Error>;
}

#[derive(Clone, Debug)]
pub enum CompileError {
    Backend(alloc::string::String),
}

impl From<mliruno::format::Error> for CompileError {
    fn from(e: mliruno::format::Error) -> Self {
        CompileError::Backend(e.0)
    }
}

pub struct Compiler {
    opt: MlirOpt,
    interfaces: Interfaces<'static>,
    pipeline: PassManager,
}

impl Default for Compiler {
    fn default() -> Self {
        let mut opt = MlirOpt::new();
        opt.load(mliruno::format::builtin::BuiltinDialect).load(mliruno::format::llvm::LlvmDialect);
        for t in mliruno::format::llvm_hand::LlvmHand::templates() {
            opt.inject(t);
        }
        let passes = Passes::upstream();
        let mut pipeline = PassManager::parse(&passes, Self::PIPELINE).expect("the pipeline names passes mlirpass always has");
        pipeline.verify_each = false;
        Self { opt, interfaces: Interfaces::upstream(), pipeline }
    }
}

impl Compiler {
    const PIPELINE: &str = "builtin.module(llvm.func(canonicalize, cse))";

    pub fn emit(&self, mlir: &str, backend: &dyn Backend) -> Result<Vec<MachineCode>, CompileError> {
        let mut body = Body::parse(Ctx::new(&self.opt, &self.interfaces), mlir, &moremath::ThreadSingle)?;
        let root = body.root;
        self.pipeline.run(&mut body, root, &moremath::ThreadSingle)?;
        Ok(backend.emit(&body, body.root)?)
    }

    pub fn stencils(&self, templates: &str, emit: &dyn StencilEmit) -> Result<Stencils, CompileError> {
        Ok(Stencils::compile(Ctx::new(&self.opt, &self.interfaces), templates, &self.pipeline, emit, &moremath::ThreadSingle)?)
    }
}
