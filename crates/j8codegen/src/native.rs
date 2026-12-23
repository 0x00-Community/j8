//! Whole graphs to machine code through mliruno: their `llvm.func`s (`lower.rs`) are optimized, their instructions
//! selected and their registers allocated for the host, and each function is encoded on its own (`print_mc`).

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[cfg(target_arch = "aarch64")]
mod a64;

use crate::codegen::Generated;
use crate::lower::{Host, Lower, Unit};
use j8ir::Graph;
use mliruno::context::Context;
use mliruno::format::dialects::builtin::BuiltinDialect;
use mliruno::format::dialects::func::{FuncDialect, FuncOp};
use mliruno::format::dialects::llvm::LlvmDialect;
use mliruno::format::{Dialect, Dialects, SsaCfg};
use mliruno::pass::{Canonicalize, CommonSubexpressionElimination, LoopHoist, P64, PassCx, PassManager};

/// Heads of innermost loops are aligned to a fetch block, unless that takes more padding than this.
const LOOP_ALIGN: usize = 16;
const LOOP_MAX_PAD: usize = 8;

/// What is known of the host's instructions. It takes long to put together (tens of milliseconds for x86) and is only read then: every backend of a process
/// can have the same.
#[derive(Clone)]
pub struct Isa(Arc<Dialects>);

/// The dialects, context and pipeline: built once, used for every function.
pub struct NativeBackend {
    dialects: Arc<Dialects>,
    ctx: Context,
    pipeline: PassManager,
}

impl Default for Isa {
    fn default() -> Self {
        let mut dialects = Dialects::new();
        #[cfg(target_arch = "aarch64")]
        dialects.add(mliruno::format::dialects::aarch64::Aarch64::default());
        #[cfg(target_arch = "x86_64")]
        dialects.add(<mliruno::format::dialects::x86::X86>::default());
        #[cfg(target_arch = "riscv64")]
        {
            let mut isa = mliruno::format::dialects::riscv::Riscv::<mliruno::format::dialects::riscv::Rv64>::default();
            isa.register_c();
            dialects.add(isa);
        }
        let mut f = FuncDialect::default();
        f.register_op::<FuncOp>();
        dialects.add(f);
        dialects.add(BuiltinDialect::all());
        dialects.add(LlvmDialect::all());
        Self(Arc::new(dialects))
    }
}

impl Isa {
    /// A backend of its own for the thread that compiles.
    pub fn backend(&self) -> NativeBackend {
        let pipeline = PassManager::new().add(Canonicalize::new()).add(CommonSubexpressionElimination::new()).add(LoopHoist::<P64>::new()).add(Canonicalize::new());
        #[cfg(target_arch = "aarch64")]
        let pipeline = {
            let mut lower = mliruno::pass::LlvmToAarch64::new();
            a64::register(lower.rules_mut());
            pipeline.add(lower).add(mliruno::pass::Aarch64RegAlloc::new())
        };
        #[cfg(target_arch = "x86_64")]
        let pipeline = pipeline.add(mliruno::pass::LlvmToX86::new()).add(mliruno::pass::X86ExtElim::new()).add(mliruno::pass::X86RegAlloc::new());
        // RV64GC, LP64D
        #[cfg(target_arch = "riscv64")]
        let pipeline = pipeline.add(<mliruno::pass::LlvmToRiscv>::rv64()).add(<mliruno::pass::RiscvRegAlloc>::new());
        let dialects = Arc::clone(&self.0);
        let mut ctx = Context::new();
        dialects.declare_traits(&mut ctx);
        NativeBackend { dialects, ctx, pipeline }
    }
}

impl Default for NativeBackend {
    /// The host's backend.
    fn default() -> Self {
        Isa::default().backend()
    }
}

impl NativeBackend {
    /// Whether code is generated for the architecture this is built for: it is one of those named by a feature, or none is.
    const HOST: bool = cfg!(any(
        all(feature = "arch-x86", target_arch = "x86_64"),
        all(feature = "arch-arm", target_arch = "aarch64"),
        all(feature = "arch-riscv", target_arch = "riscv64"),
        all(not(any(feature = "arch-x86", feature = "arch-arm", feature = "arch-riscv")), any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))
    ));

    /// The machine code of each of a WebAssembly function's graphs.
    pub fn wasm(&self, graphs: &[Graph]) -> Result<Vec<Vec<u8>>, String> {
        let mut unit = Unit::new(&self.ctx, &self.dialects);
        for (i, g) in graphs.iter().enumerate() {
            unit = Lower::wasm(&format!("f{i}"), g, unit)?;
        }
        self.compile(unit.finish())
    }

    /// The machine code of a JavaScript function's graph, its exits and its helper calls.
    pub fn js(&self, g: &Graph, host: &Host<'_>) -> Result<Generated, String> {
        let (unit, mut out) = Lower::js("js", g, host, Unit::new(&self.ctx, &self.dialects))?;
        out.bytes = self.compile(unit.finish())?.pop().ok_or("no code")?;
        Ok(out)
    }

    /// The machine code of each `llvm.func` of the module.
    fn compile(&self, mut ssa: SsaCfg<'_>) -> Result<Vec<Vec<u8>>, String> {
        if !Self::HOST {
            return Err(format!("no code is generated for {}", std::env::consts::ARCH));
        }
        let exec = functable::SingleThreadExecutor;
        self.pipeline.run(PassCx::new(&self.ctx, &self.dialects), &mut ssa, &exec).map_err(|e| format!("{e}\n{}", self.dialects.print(&self.ctx, &ssa, false, &exec)))?;
        let mut out = Vec::new();
        for (name, region) in Self::functions(&ssa) {
            let (bytes, fixups) = self.dialects.print_mc(&self.ctx, &ssa, region, LOOP_ALIGN, LOOP_MAX_PAD).map_err(|e| format!("@{name}: {e}"))?.into_parts();
            // Everything outside is called by address, so nothing is left to patch.
            if let Some(x) = fixups.first() {
                return Err(format!("@{name} refers to {:?}", x.target));
            }
            out.push(bytes);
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

#[cfg(test)]
mod tests {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use super::NativeBackend;

    fn assemble(b: &NativeBackend, module: &str) -> Result<Vec<Vec<u8>>, String> {
        b.compile(b.dialects.parse(&b.ctx, module, &functable::SingleThreadExecutor).map_err(|e| e.to_string())?)
    }

    #[test]
    fn code_needs_the_feature_of_the_host() {
        let made = assemble(&NativeBackend::default(), "module {\n}\n");
        assert_eq!(made.is_ok(), NativeBackend::HOST, "{made:?}");
    }

    #[test]
    fn a_loop_runs() {
        if !NativeBackend::HOST {
            return;
        }
        let b = NativeBackend::default();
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
        let fs = assemble(&b, m).unwrap_or_else(|e| panic!("{e}"));
        let f = &fs[0];
        let mut arena = crate::arena::Arena::default();
        let at = arena.place(f).expect("placed");
        let run: extern "C" fn(i64) -> i64 = unsafe { core::mem::transmute(at) };
        assert_eq!(run(100), 4950);
    }
}
