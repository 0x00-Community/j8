//! The graph j8 compiles hot code from, whatever bytecode it came from.

extern crate alloc;

mod graph;
mod opt;
mod shared;

pub use graph::*;
pub use opt::simplify;
pub use shared::*;
