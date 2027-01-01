//! j8's JIT: when to compile, what runs, and the way back to the interpreter.
//!
//! Hot code goes from bytecode to a graph to machine code by jellygas. This crate says what the instructions of WebAssembly (`wasm_source`) and of
//! JavaScript (`js_source`, `js_nodes`) mean; it counts, installs, enters and leaves the code, and has the functions that calls.

extern crate alloc;

mod background;
mod callback;
mod entries;
mod js;
mod js_flow;
mod js_nodes;
mod js_source;
mod runtime;
mod shared;
mod sysv;
mod wasm;
mod wasm_source;

pub use background::Machine;
pub use js::Jit;
