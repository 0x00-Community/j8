//! Whole graphs to machine code through mliruno: their `llvm.func`s (`lower.rs`) are optimized (mem2reg, canonicalize, CSE,
//! LICM), its instructions are selected and its registers allocated for the host (`convert-llvm-to-aarch64`,
//! `aarch64-regalloc`) and each function is encoded on its own (`print_mc`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
mod a64;

use crate::lower::Lower;
use j8ir::Graph;
use mliruno::context::Context;
use mliruno::format::dialects::func::FuncOp;
use mliruno::format::{Dialects, SsaCfg};
use mliruno::pass::{PassCx, PassManager};

/// Heads of innermost loops are aligned to a fetch block, unless that takes more padding than this.
const LOOP_ALIGN: usize = 16;
const LOOP_MAX_PAD: usize = 8;

/// One function's machine code.
pub struct Native {
    pub bytes: Vec<u8>,
    /// What it refers to outside itself, which nothing here patches.
    pub symbols: Vec<String>,
}

/// The dialects, context and pipeline: built once, used for every function.
pub struct Backend {
    dialects: Dialects,
    ctx: Context,
    pipeline: PassManager,
}

impl Backend {
    /// The host's backend.
    #[cfg(target_arch = "aarch64")]
    pub fn host() -> Option<Self> {
        use mliruno::format::Dialect;
        use mliruno::format::dialects::builtin::BuiltinDialect;
        use mliruno::format::dialects::func::FuncDialect;
        use mliruno::format::dialects::llvm::LlvmDialect;
        use mliruno::pass::{Canonicalize, CommonSubexpressionElimination, LoopInvariantCodeMotion, Mem2Reg};
        let mut dialects = Dialects::new();
        dialects.add(mliruno::format::dialects::aarch64::Aarch64::default());
        let pipeline = PassManager::new()
            .add(Mem2Reg::new())
            .add(Canonicalize::new())
            .add(CommonSubexpressionElimination::new())
            .add(LoopInvariantCodeMotion::new())
            .add(Canonicalize::new())
            .add({
                let mut lower = mliruno::pass::LlvmToAarch64::new();
                a64::register(lower.rules_mut());
                lower
            })
            .add(mliruno::pass::Aarch64RegAlloc::new());
        let mut f = FuncDialect::default();
        f.register_op::<FuncOp>();
        dialects.add(f);
        dialects.add(BuiltinDialect::all());
        dialects.add(LlvmDialect::all());
        let mut ctx = Context::new();
        dialects.declare_traits(&mut ctx);
        Some(Self { dialects, ctx, pipeline })
    }

    /// mliruno selects no instructions for this host yet.
    #[cfg(not(target_arch = "aarch64"))]
    pub fn host() -> Option<Self> {
        None
    }

    /// The machine code of each graph.
    pub fn compile(&self, graphs: &[Graph]) -> Result<Vec<Native>, String> {
        let mut module = String::from("module {\n");
        for (i, g) in graphs.iter().enumerate() {
            module.push_str(&Lower::function(&format!("f{i}"), g)?);
        }
        module.push_str("}\n");
        self.assemble(&module).map_err(|e| format!("{e}\n{module}"))
    }

    /// Compiles the `llvm.func`s of `module` (one `builtin.module`).
    fn assemble(&self, module: &str) -> Result<Vec<Native>, String> {
        let exec = moremath::ThreadSingle;
        let mut ssa = self.dialects.parse(&self.ctx, module, &exec).map_err(|e| format!("parse: {e}"))?;
        self.pipeline.run(PassCx::new(&self.ctx, &self.dialects), &mut ssa, &exec).map_err(|e| format!("{e}"))?;
        let mut out = Vec::new();
        for (name, region) in Self::functions(&ssa) {
            let (bytes, fixups) = self.dialects.print_mc(&self.ctx, &ssa, region, LOOP_ALIGN, LOOP_MAX_PAD).map_err(|e| format!("@{name}: {e}"))?.into_parts();
            let symbols = fixups.iter().map(|x| format!("{:?}", x.target)).collect();
            out.push(Native { bytes, symbols });
        }
        Ok(out)
    }

    /// The bodies of the `func.func`s, at the top or in a `builtin.module`.
    fn functions(ssa: &SsaCfg<'_>) -> Vec<(String, mliruno::context::RegionId)> {
        let mut out = Vec::new();
        let mut blocks = alloc::vec![ssa.top()];
        while let Some(b) = blocks.pop() {
            for op in ssa.block(b).ops() {
                if let Some(f) = ssa.op(op).get::<FuncOp>() {
                    if let Some(&r) = ssa.op(op).regions().first()
                        && !ssa.region(r).blocks().is_empty()
                    {
                        out.push((String::from(&*f.sym_name), r));
                    }
                } else if ssa.op(op).name() == "builtin.module" {
                    for &r in ssa.op(op).regions() {
                        blocks.extend(ssa.region(r).blocks().iter().rev());
                    }
                }
            }
        }
        out
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::Backend;

    #[test]
    fn a_loop_runs() {
        let b = Backend::host().expect("an aarch64 backend");
        let m = r#"module {
  llvm.func @sum(%n: i64) -> i64 {
    %one = llvm.mlir.constant(1 : i64) : i64
    %s = llvm.alloca %one x i64 : (i64) -> !llvm.ptr
    %i = llvm.alloca %one x i64 : (i64) -> !llvm.ptr
    %z = llvm.mlir.constant(0 : i64) : i64
    llvm.store %z, %s : i64, !llvm.ptr
    llvm.store %z, %i : i64, !llvm.ptr
    llvm.br ^head
  ^head:
    %iv = llvm.load %i : !llvm.ptr -> i64
    %c = llvm.icmp "slt" %iv, %n : i64
    llvm.cond_br %c, ^body, ^done
  ^body:
    %sv = llvm.load %s : !llvm.ptr -> i64
    %sv2 = llvm.add %sv, %iv : i64
    llvm.store %sv2, %s : i64, !llvm.ptr
    %iv2 = llvm.add %iv, %one : i64
    llvm.store %iv2, %i : i64, !llvm.ptr
    llvm.br ^head
  ^done:
    %r = llvm.load %s : !llvm.ptr -> i64
    llvm.return %r : i64
  }
}
"#;
        let fs = b.assemble(m).unwrap_or_else(|e| panic!("{e}"));
        let f = &fs[0];
        assert_eq!(f.symbols.len(), 0);
        let mut arena = crate::arena::Arena::default();
        let at = arena.place(&f.bytes, |_, _| {}).expect("placed");
        let run: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(at) };
        assert_eq!(run(100), 4950);
    }
}
