//! The WebAssembly tier: a hot function's graphs (`j8graph`) compiled as a whole through mliruno and installed.

use alloc::vec::Vec;

use j8codegen::{Arena, NativeBackend};
use j8executor::{WasmJitFunction, WasmMachine, WasmTier};
use j8lockfree::{AtomicRefCell, OnceBox};

struct Code(Arena);

unsafe impl Send for Code {}

unsafe impl Sync for Code {}

/// mliruno's backend, used by one compilation at a time.
struct Shared(AtomicRefCell<NativeBackend>);

// SAFETY: the backend is only reached through the `AtomicRefCell`, so by one thread at a time.
unsafe impl Send for Shared {}

unsafe impl Sync for Shared {}

pub struct WasmJit {
    threshold: u32,
    backend: OnceBox<Option<Shared>>,
    code: AtomicRefCell<Code>,
    log: bool,
}

impl WasmJit {
    pub const THRESHOLD: u32 = 16;

    fn backend(&self) -> Option<&Shared> {
        self.backend.get_or_init(|| NativeBackend::host().map(|b| Shared(AtomicRefCell::new(b)))).as_ref()
    }

    pub fn ready(&self) -> bool {
        self.backend().is_some()
    }
}

impl Default for WasmJit {
    fn default() -> Self {
        Self::from(Self::THRESHOLD)
    }
}

impl From<u32> for WasmJit {
    fn from(threshold: u32) -> Self {
        Self { threshold, backend: OnceBox::default(), code: AtomicRefCell::new(Code(Arena::default())), log: std::env::var_os("J8_WASM_JIT_LOG").is_some() }
    }
}

impl WasmTier for WasmJit {
    fn threshold(&self) -> u32 {
        self.threshold
    }

    fn compile(&self, f: &WasmJitFunction<'_>) -> Option<WasmMachine> {
        let graphs = j8graph::wasm_graphs(f, self.log)?;
        let compiled = self.backend()?.0.try_borrow_mut()?.compile(&graphs);
        let natives = match compiled {
            Ok(n) => n,
            Err(e) => {
                if self.log {
                    std::eprintln!("j8jit: wasm function did not compile: {e}");
                }
                return None;
            }
        };
        let mut entries = Vec::new();
        for n in &natives {
            if !n.symbols.is_empty() {
                if self.log {
                    std::eprintln!("j8jit: wasm function refers to symbols {:?}", n.symbols);
                }
                return None;
            }
            let addr = self.code.try_borrow_mut()?.0.place(&n.bytes, |_, _| {})?;
            entries.push(u64::try_from(addr).ok()?);
        }
        let call = *entries.first()?;
        Some(WasmMachine { call, osr: entries.get(1).copied().unwrap_or(call) })
    }
}
