//! WebAssembly functions: a hot one is compiled by jellygas (`wasm_source`) and placed, and the executor calls the code.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use alloc::{format, vec};
use core::any::Any;

use j8executor::{Compiled, WasmCtx, WasmJitFunction, WasmMachine};
use jellygas::{Backend, Code, Graph, Host};

use crate::background::{Answer, guarded};
use crate::js::{Jit, Work};
use crate::wasm_source::{Wasm, WasmSource};

/// A function that is being compiled in the background.
pub struct Pending {
    /// Keeps the address that names it its own (`WasmJitFunction::owner`).
    #[expect(dead_code, reason = "held, not read")]
    owner: Arc<dyn Any + Send + Sync>,
    answer: Answer<Machine>,
}

/// The machine code of a function's graphs.
type Machine = Result<Vec<jellygas::Compiled>, String>;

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

    pub fn place(&mut self, made: jellygas::Compiled) -> Result<u64, String> {
        let code = match &mut self.code {
            Some(code) => code,
            none => none.insert(Code::new()?),
        };
        self.bytes += made.size();
        Ok(code.install(made)? as usize as u64)
    }
}

/// Whether code is generated for the architecture this is built for: it is one of those named by a feature, or none is.
const HOST: bool = cfg!(any(
    all(feature = "arch-x86", target_arch = "x86_64"),
    all(feature = "arch-arm", target_arch = "aarch64"),
    all(feature = "arch-riscv", target_arch = "riscv64"),
    all(not(any(feature = "arch-x86", feature = "arch-arm", feature = "arch-riscv")), any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))
));

/// The graphs of a function: entered by a call and, when it has loops, at the head of the loop `WasmCtx::osr` names.
fn graphs(f: &WasmJitFunction<'_>) -> Result<Vec<Graph<Wasm>>, String> {
    if !HOST {
        return Err(format!("no code is generated for {}", std::env::consts::ARCH));
    }
    let cells = WasmSource::cells(f);
    let heads = WasmSource::new(f, &cells, true).heads();
    let mut graphs = vec![Graph::build(&WasmSource::new(f, &cells, false), 0)?];
    if !heads.is_empty() {
        graphs.push(Graph::build_from(&WasmSource::new(f, &cells, true), &heads)?);
    }
    graphs.iter_mut().for_each(Graph::optimize);
    Ok(graphs)
}

/// They never go back to the interpreter and ask it themselves whether to go on, so the host is asked for nothing.
fn compile(backend: &Backend, graphs: &[Graph<Wasm>], function: u64) -> Machine {
    let host = Host { resume: 0, poll: 0, first: 0 };
    (0..).zip(graphs).map(|(i, g): (u32, _)| backend.compile(g, &format!("wasm {function:x} {i}"), 2 + WasmCtx::PARAMS, &host)).collect()
}

impl Jit {
    pub(crate) fn wasm_code(&self, f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        let made = match self.take_wasm(f.this) {
            Some(mut p) => match p.answer.try_take() {
                Some(made) => made,
                None => {
                    self.keep_wasm(f.this, p);
                    return Compiled::Later;
                }
            },
            None => {
                let graphs = match guarded(|| graphs(f)) {
                    Some(Ok(graphs)) => graphs,
                    Some(Err(e)) => return self.interpreted(&e),
                    None => return Compiled::Never,
                };
                let this = f.this;
                match self.work(move |c| compile(c.wasm(), &graphs, this)) {
                    Work::Done(made) => made,
                    Work::Later(answer) => {
                        self.keep_wasm(f.this, Pending { owner: Arc::clone(&f.owner), answer });
                        return Compiled::Later;
                    }
                }
            }
        };
        let placed = made.map(|codes| codes?.into_iter().map(|code| self.place(code)).collect::<Result<Vec<_>, _>>());
        match placed {
            Some(Ok(entries)) => {
                let call = entries[0];
                Compiled::Ready(WasmMachine { call, osr: entries.get(1).copied().unwrap_or(call) })
            }
            Some(Err(e)) => self.interpreted(&e),
            None => Compiled::Never,
        }
    }

    fn interpreted(&self, why: &str) -> Compiled<WasmMachine> {
        if self.logs() {
            std::eprintln!("j8jit: a wasm function stays interpreted: {why}");
        }
        Compiled::Never
    }
}
