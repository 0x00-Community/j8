//! j8's JIT: when to compile, what runs, and the way back to the interpreter.
//!
//! Hot code goes from bytecode to a graph to machine code: that of WebAssembly by jellygas (`wasm_source`), that of JavaScript by `j8graph`, `j8ir` and
//! `j8codegen`. This crate counts, installs, enters and leaves it, and
//! has the functions it calls.

extern crate alloc;

mod background;
mod callback;
mod entries;
mod js;
mod runtime;
mod wasm;
mod wasm_source;

pub use js::Jit;
