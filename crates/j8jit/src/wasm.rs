//! WebAssembly functions: a hot one is compiled by jellygas (`wasm_source`) and placed, and the executor calls the code.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;

use j8executor::{Compiled, WasmCtx, WasmEntrance, WasmJitFunction};
use jellygas::{Backend, Graph, Host};

use crate::background::{Answer, HOST};
use crate::js::{Jit, Work};
use crate::wasm_source::WasmSource;

/// A function that is being compiled in the background.
pub struct Pending {
    /// Keeps the address that names it its own.
    #[expect(dead_code, reason = "held, not read")]
    function: Arc<WasmJitFunction>,
    answer: Answer<Machine>,
}

/// Which function is compiled, and for what.
pub type Asked = (u64, WasmEntrance);

type Machine = Result<jellygas::Compiled, String>;

/// No code of JavaScript has this number, so none has this one for an exit, of which there are none here.
const FIRST: u64 = (u32::MAX as u64) << u32::BITS;

/// The code never goes back to the interpreter and asks it itself whether to go on, so the host is asked for nothing.
fn compile(backend: &Backend, f: &WasmJitFunction) -> Machine {
    if !HOST {
        return Err(format!("no code is generated for {}", std::env::consts::ARCH));
    }
    let (looped, cells) = (f.entrance == WasmEntrance::Loop, WasmSource::cells(f));
    let source = WasmSource::new(f, &cells, looped);
    let mut graph = if looped { Graph::build_from(&source, &source.heads())? } else { Graph::build(&source, 0)? };
    graph.optimize();
    let host = Host { resume: 0, poll: 0, first: FIRST, values: <jellygas::Context>::AT };
    backend.compile(&graph, &format!("wasm {:x} {:?}", f.this, f.entrance), 2 + WasmCtx::PARAMS, &host)
}

impl Jit {
    pub(crate) fn wasm_code(&self, f: WasmJitFunction) -> Compiled<u64> {
        let asked = (f.this, f.entrance);
        let pending = self.pending_wasm().get_mut(&asked).map(|p| p.answer.try_take());
        let made = match pending {
            Some(None) => return Compiled::Later,
            Some(Some(made)) => {
                self.pending_wasm().remove(&asked);
                made
            }
            None => {
                let function = Arc::new(f);
                let f = Arc::clone(&function);
                match self.work(move |c| compile(c.backend(), &f)) {
                    Work::Done(made) => made,
                    Work::Later(answer) => {
                        self.pending_wasm().insert(asked, Pending { function, answer });
                        return Compiled::Later;
                    }
                }
            }
        };
        match made.map(|code| self.place(code?)) {
            Some(Ok(entry)) => Compiled::Ready(entry),
            Some(Err(why)) => {
                if self.logs() {
                    std::eprintln!("j8jit: a wasm function stays interpreted: {why}");
                }
                Compiled::Never
            }
            None => Compiled::Never,
        }
    }
}
