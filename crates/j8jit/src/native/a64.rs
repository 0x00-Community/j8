//! Instruction selection for the llvm intrinsics wasm needs that `convert-llvm-to-aarch64` has no rules for: they go
//! into its rule table. Values follow its convention: integers in 64-bit `x` registers (an `i32` sign-extended),
//! floats in `s` / `d`; operands come from, and results go back to, the llvm types through
//! `builtin.unrealized_conversion_cast`, which the pass reconciles.

use mliruno::context::{FloatKind, IntoStatic, OpId, Type, ValueId};
use mliruno::format::dialects::aarch64::{Clz, FloatReg, Fmax, Fmin, FpSize, Fpr, Frint, Fsqrt, Gpr, Rbit, Round, Ubfm};
use mliruno::format::dialects::builtin::UnrealizedConversionCast;
use mliruno::format::dialects::llvm::{CountLeadingZerosOp, CountTrailingZerosOp, FCeilOp, FFloorOp, FTruncOp, MaximumOp, MinimumOp, RoundEvenOp, SqrtOp};
use mliruno::pass::{Rewriter, Rule, RuleTable};

const X: Gpr = Gpr { wide: true, num: None };
const W: Gpr = Gpr { wide: false, num: None };

/// What register an llvm type lives in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    I32,
    I64,
    F(FpSize),
}

impl Class {
    fn of(t: &Type<'_>) -> Option<Self> {
        match t {
            Type::Integer { width: 32, .. } => Some(Self::I32),
            Type::Integer { width: 64, .. } => Some(Self::I64),
            Type::Float(FloatKind::F32) => Some(Self::F(FpSize::S)),
            Type::Float(FloatKind::F64) => Some(Self::F(FpSize::D)),
            _ => None,
        }
    }

    fn virt(self) -> Type<'static> {
        match self {
            Self::I32 | Self::I64 => X.into(),
            Self::F(size) => Fpr { size, num: None }.into(),
        }
    }
}

/// Inserts before one op, converting to and from the llvm types.
struct At<'r, 's, 'a> {
    rw: &'r mut Rewriter<'s, 'a>,
    op: OpId,
}

impl<'a> At<'_, '_, 'a> {
    /// llvm value `v` in its register.
    fn get(&mut self, v: ValueId) -> Option<ValueId> {
        let to = Class::of(self.rw.ssa().value(v).ty())?.virt();
        if *self.rw.ssa().value(v).ty() == to {
            return Some(v);
        }
        if let Some(c) = self.rw.ssa().value(v).defining::<UnrealizedConversionCast>()
            && let [input] = c.inputs[..]
            && *self.rw.ssa().value(input).ty() == to
        {
            return Some(input);
        }
        Some(self.cast(v, to))
    }

    fn cast(&mut self, v: ValueId, to: Type<'static>) -> ValueId {
        self.rw.create_value(&UnrealizedConversionCast { inputs: alloc::vec![v], outputs: alloc::vec![to], ..Default::default() }, self.op)
    }

    fn v<T: mliruno::context::Op<'a>>(&mut self, t: &T) -> ValueId {
        self.rw.create_value(t, self.op)
    }

    /// Replaces the op's one result with `v` and erases it.
    fn done(self, v: ValueId) -> bool {
        let old = self.rw.ssa().results(self.op)[0];
        let v = if self.rw.ssa().value(old).has_uses() {
            let ty = self.rw.ssa().value(old).ty().clone().into_static();
            self.rw.create_value(&UnrealizedConversionCast { inputs: alloc::vec![v], outputs: alloc::vec![ty], ..Default::default() }, self.op)
        } else {
            v
        };
        self.rw.replace(self.op, &[v]);
        true
    }
}

/// `clz` (`ctz` = `rbit` then `clz`); an `i32` on the `w` form, zero-extended back (the count is small).
fn count(rw: &mut Rewriter<'_, '_>, op: OpId, x: ValueId, res: &Type<'_>, trailing: bool) -> bool {
    let Some(c @ (Class::I32 | Class::I64)) = Class::of(res) else { return false };
    let mut at = At { rw, op };
    let Some(rn) = at.get(x) else { return false };
    let rd = if c == Class::I32 { W } else { X };
    let rn = if trailing { at.v(&Rbit { rn, rd, ..Default::default() }) } else { rn };
    let n = at.v(&Clz { rn, rd, ..Default::default() });
    let n = if c == Class::I32 { at.v(&Ubfm { rn: n, rd: X, immr: 0, imms: 31, ..Default::default() }) } else { n };
    at.done(n)
}

struct Ctlz;

impl<'a> Rule<'a> for Ctlz {
    type Root = CountLeadingZerosOp;

    fn rewrite(&self, r: &CountLeadingZerosOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        count(rw, op, r.in_, &r.res, false)
    }
}

struct Cttz;

impl<'a> Rule<'a> for Cttz {
    type Root = CountTrailingZerosOp;

    fn rewrite(&self, r: &CountTrailingZerosOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        count(rw, op, r.in_, &r.res, true)
    }
}

/// A one-operand float instruction.
#[derive(Clone, Copy)]
enum Unary {
    Sqrt,
    Round(Round),
}

fn unary(rw: &mut Rewriter<'_, '_>, op: OpId, x: ValueId, res: &Type<'_>, k: Unary) -> bool {
    let Some(Class::F(size)) = Class::of(res) else { return false };
    let mut at = At { rw, op };
    let Some(rn) = at.get(x) else { return false };
    let v = match k {
        Unary::Sqrt => at.v(&Fsqrt { rn, rd: FloatReg { size, num: None }, ..Default::default() }),
        Unary::Round(round) => at.v(&Frint { rn, rd: Fpr { size, num: None }, round }),
    };
    at.done(v)
}

struct Sqrt;

impl<'a> Rule<'a> for Sqrt {
    type Root = SqrtOp;

    fn rewrite(&self, r: &SqrtOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        unary(rw, op, r.in_, &r.res, Unary::Sqrt)
    }
}

struct Ceil;

impl<'a> Rule<'a> for Ceil {
    type Root = FCeilOp;

    fn rewrite(&self, r: &FCeilOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        unary(rw, op, r.in_, &r.res, Unary::Round(Round::P))
    }
}

struct Floor;

impl<'a> Rule<'a> for Floor {
    type Root = FFloorOp;

    fn rewrite(&self, r: &FFloorOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        unary(rw, op, r.in_, &r.res, Unary::Round(Round::M))
    }
}

struct Trunc;

impl<'a> Rule<'a> for Trunc {
    type Root = FTruncOp;

    fn rewrite(&self, r: &FTruncOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        unary(rw, op, r.in_, &r.res, Unary::Round(Round::Z))
    }
}

struct RoundEven;

impl<'a> Rule<'a> for RoundEven {
    type Root = RoundEvenOp;

    fn rewrite(&self, r: &RoundEvenOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        unary(rw, op, r.in_, &r.res, Unary::Round(Round::N))
    }
}

/// `fmin` / `fmax`: NaN if either is, and -0 below +0, as `llvm.intr.minimum` / `maximum` (and wasm) want.
fn minmax(rw: &mut Rewriter<'_, '_>, op: OpId, a: ValueId, b: ValueId, res: &Type<'_>, max: bool) -> bool {
    let Some(Class::F(size)) = Class::of(res) else { return false };
    let mut at = At { rw, op };
    let (Some(rn), Some(rm)) = (at.get(a), at.get(b)) else { return false };
    let rd = FloatReg { size, num: None };
    let v = if max { at.v(&Fmax { rn, rm, rd, ..Default::default() }) } else { at.v(&Fmin { rn, rm, rd, ..Default::default() }) };
    at.done(v)
}

struct Minimum;

impl<'a> Rule<'a> for Minimum {
    type Root = MinimumOp;

    fn rewrite(&self, r: &MinimumOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        minmax(rw, op, r.a, r.b, &r.res, false)
    }
}

struct Maximum;

impl<'a> Rule<'a> for Maximum {
    type Root = MaximumOp;

    fn rewrite(&self, r: &MaximumOp, op: OpId, rw: &mut Rewriter<'_, 'a>) -> bool {
        minmax(rw, op, r.a, r.b, &r.res, true)
    }
}

pub(super) fn register(t: &mut RuleTable) {
    t.add(Ctlz).add(Cttz).add(Sqrt).add(Ceil).add(Floor).add(Trunc).add(RoundEven).add(Minimum).add(Maximum);
}
