//! Whole functions to machine code through mliruno: an `llvm.func` module is optimized (mem2reg, canonicalize, CSE,
//! LICM), its instructions are selected and its registers allocated for the host (`convert-llvm-to-aarch64`,
//! `aarch64-regalloc`) and each function is encoded on its own (`print_mc`). What a function calls by name is left
//! as a relocation for whoever places the bytes.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
mod a64;

use mliruno::context::Context;
use mliruno::format::dialects::func::FuncOp;
use mliruno::format::{Dialects, SsaCfg, Target};
use mliruno::pass::{PassCx, PassManager};

/// One function's machine code.
pub struct Native {
    pub bytes: Vec<u8>,
    /// `(offset of the instruction, fixup, symbol)`: what is still to be patched.
    pub relocs: Vec<(usize, &'static str, String)>,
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

    /// Compiles the `llvm.func`s of `module` (one `builtin.module`).
    pub fn compile(&self, module: &str) -> Result<Vec<Native>, String> {
        let exec = moremath::ThreadSingle;
        let mut ssa = self.dialects.parse(&self.ctx, module, &exec).map_err(|e| format!("parse: {e}"))?;
        self.pipeline.run(PassCx::new(&self.ctx, &self.dialects), &mut ssa, &exec).map_err(|e| format!("{e}"))?;
        let mut out = Vec::new();
        for (name, region) in Self::functions(&ssa) {
            let (bytes, fixups) = self.dialects.print_mc(&self.ctx, &ssa, region).map_err(|e| format!("@{name}: {e}"))?.into_parts();
            let mut relocs = Vec::new();
            for x in fixups {
                let Target::Symbol(sym) = &x.target else { return Err(format!("@{name}: a fixup to {:?} was left", x.target)) };
                let op = x.op.ok_or_else(|| format!("@{name}: a fixup without its op"))?;
                let ns = ssa.op_ref(op).data().dialect();
                let fixup = self.dialects.fixups(ns).and_then(|f| f.name(x.kind)).ok_or_else(|| format!("@{name}: fixup kind {} of {ns}", x.kind.0))?;
                relocs.push((x.insn, fixup, String::from(&**sym)));
            }
            out.push(Native { bytes, relocs });
        }
        Ok(out)
    }

    /// The bodies of the `func.func`s, at the top or in a `builtin.module`.
    fn functions(ssa: &SsaCfg<'_>) -> Vec<(String, mliruno::context::RegionId)> {
        let mut out = Vec::new();
        let mut blocks = alloc::vec![ssa.top()];
        while let Some(b) = blocks.pop() {
            for op in ssa.block_ops(b) {
                if let Some(f) = ssa.get::<FuncOp>(op) {
                    if let Some(&r) = ssa.regions(op).first()
                        && !ssa.blocks(r).is_empty()
                    {
                        out.push((String::from(&*f.sym_name), r));
                    }
                } else if ssa.name(op) == "builtin.module" {
                    for &r in ssa.regions(op) {
                        blocks.extend(ssa.blocks(r).iter().rev());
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
        let fs = b.compile(m).unwrap_or_else(|e| panic!("{e}"));
        let f = &fs[0];
        assert_eq!(f.relocs, [] as [(usize, &str, std::string::String); 0]);
        let mut arena = crate::arena::Arena::default();
        let at = arena.place(&f.bytes, |_, _| {}).expect("placed");
        let run: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(at) };
        assert_eq!(run(100), 4950);
    }
}
