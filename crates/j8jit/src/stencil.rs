use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use mliruno::format::SsaCfg;

use crate::compile::Error;

/// Where a stencil's code takes a value it only learns when it is copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoleKind {
    /// Eight bytes, an absolute value (a constant, an address).
    Abs64,
    /// Four bytes, a signed displacement written as is (a frame slot's offset).
    Disp32,
    /// Four bytes, a jump: the target's position minus the end of the four bytes.
    Rel32,
    /// An AArch64 `b`: its low 26 bits take the distance to the target in instructions.
    Branch26,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hole {
    pub(crate) at: usize,
    pub(crate) kind: HoleKind,
    /// The symbol the template named for it (`@hole.0`, `@slot.1`, `@jump.0`, a runtime function).
    pub(crate) name: String,
}

/// Machine code compiled once from one template function, to be copied and patched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stencil {
    pub(crate) name: String,
    pub(crate) code: Vec<u8>,
    pub(crate) holes: Vec<Hole>,
}

impl Stencil {
    pub(crate) fn abs64(out: &mut [u8], at: usize, value: u64) {
        out[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    pub(crate) fn disp32(out: &mut [u8], at: usize, value: i32) {
        out[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    #[expect(clippy::cast_possible_wrap, reason = "code offsets are far below 2^63")]
    #[expect(clippy::cast_possible_truncation, reason = "a two's-complement branch offset, masked to its field")]
    #[expect(clippy::cast_sign_loss, reason = "a two's-complement branch offset, masked to its field")]
    pub(crate) fn branch26(out: &mut [u8], at: usize, target: usize) {
        let words = (target as i64 - at as i64) / 4;
        let mut insn = u32::from_le_bytes([out[at], out[at + 1], out[at + 2], out[at + 3]]);
        insn = (insn & !0x03FF_FFFF) | (words as u32 & 0x03FF_FFFF);
        out[at..at + 4].copy_from_slice(&insn.to_le_bytes());
    }

    #[expect(clippy::cast_possible_wrap, reason = "code offsets are far below 2^63")]
    pub(crate) fn rel32(out: &mut [u8], at: usize, target: usize) {
        let rel = target as i64 - (at as i64 + 4);
        Self::disp32(out, at, i32::try_from(rel).unwrap_or(i32::MAX));
    }
}

/// A backend that emits each template function as a stencil.
pub(crate) trait StencilEmit {
    fn stencils(&self, ssa: &SsaCfg<'_>) -> Result<Vec<Stencil>, Error>;
}

/// The fast path: templates go through the pipeline and the backend once; afterwards code is only
/// copied and patched.
pub(crate) struct Stencils {
    all: Vec<Stencil>,
    by_name: BTreeMap<String, usize>,
}

impl Stencils {
    pub(crate) fn new(all: Vec<Stencil>) -> Self {
        let by_name = all.iter().enumerate().map(|(i, s)| (s.name.clone(), i)).collect();
        Self { all, by_name }
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Stencil> {
        self.by_name.get(name).map(|&i| &self.all[i])
    }
}
