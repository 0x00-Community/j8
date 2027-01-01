//! Instructions on vectors as instructions on numbers: a `v128` is two registers, and the common instructions become one for each of its halves or quarters.
//! The interpreter runs the others, over their own registers.

use j8bytecode::{Arg, Constant, Ext, Fmt, Insn, Op as Bc};
use jellygas::{Access, Binary, Compare, Convert, Op, Rep, V};

use super::{At, R, WasmSource, scalar};

/// A vector: its low and its high half.
type Wide = [V; 2];

/// The instruction on numbers that `op` is for each of its lanes, of which it has this many.
fn by_lane(op: Bc) -> Option<(usize, Bc)> {
    use Bc as O;
    Some(match op {
        O::S128And => (2, O::And64),
        O::S128Or => (2, O::Or64),
        O::S128Xor => (2, O::Xor64),
        O::I64x2Add => (2, O::Add64),
        O::I64x2Sub => (2, O::Sub64),
        O::I64x2Mul => (2, O::Mul64),
        O::I64x2Eq => (2, O::Seq64),
        O::I64x2Ne => (2, O::Sne64),
        O::I64x2LtS => (2, O::Slt64),
        O::I64x2GtS => (2, O::Sgt64),
        O::I64x2LeS => (2, O::Sle64),
        O::I64x2GeS => (2, O::Sge64),
        O::F64x2Add => (2, O::FAdd),
        O::F64x2Sub => (2, O::FSub),
        O::F64x2Mul => (2, O::FMul),
        O::F64x2Div => (2, O::FDiv),
        O::F64x2Min => (2, O::FMin),
        O::F64x2Max => (2, O::FMax),
        O::F64x2Abs => (2, O::FAbs),
        O::F64x2Neg => (2, O::FNeg),
        O::F64x2Sqrt => (2, O::FSqrt),
        O::F64x2Ceil => (2, O::FCeil),
        O::F64x2Floor => (2, O::FFloor),
        O::F64x2Trunc => (2, O::FTrunc),
        O::F64x2NearestInt => (2, O::FNearest),
        O::F64x2Eq => (2, O::FEq),
        O::F64x2Ne => (2, O::FNe),
        O::F64x2Lt => (2, O::FLt),
        O::F64x2Gt => (2, O::FGt),
        O::F64x2Le => (2, O::FLe),
        O::F64x2Ge => (2, O::FGe),
        O::I32x4Add => (4, O::Add32),
        O::I32x4Sub => (4, O::Sub32),
        O::I32x4Mul => (4, O::Mul32),
        O::I32x4Eq => (4, O::Seq32),
        O::I32x4Ne => (4, O::Sne32),
        O::I32x4LtS => (4, O::Slt32),
        O::I32x4LtU => (4, O::SltU),
        O::I32x4GtS => (4, O::Sgt32),
        O::I32x4GtU => (4, O::SgtU),
        O::I32x4LeS => (4, O::Sle32),
        O::I32x4LeU => (4, O::SleU),
        O::I32x4GeS => (4, O::Sge32),
        O::I32x4GeU => (4, O::SgeU),
        O::F32x4Add => (4, O::F32Add),
        O::F32x4Sub => (4, O::F32Sub),
        O::F32x4Mul => (4, O::F32Mul),
        O::F32x4Div => (4, O::F32Div),
        O::F32x4Min => (4, O::F32Min),
        O::F32x4Max => (4, O::F32Max),
        O::F32x4Abs => (4, O::F32Abs),
        O::F32x4Neg => (4, O::F32Neg),
        O::F32x4Sqrt => (4, O::F32Sqrt),
        O::F32x4Ceil => (4, O::F32Ceil),
        O::F32x4Floor => (4, O::F32Floor),
        O::F32x4Trunc => (4, O::F32Trunc),
        O::F32x4NearestInt => (4, O::F32Nearest),
        O::F32x4Eq => (4, O::F32Eq),
        O::F32x4Ne => (4, O::F32Ne),
        O::F32x4Lt => (4, O::F32Lt),
        O::F32x4Gt => (4, O::F32Gt),
        O::F32x4Le => (4, O::F32Le),
        O::F32x4Ge => (4, O::F32Ge),
        O::F32x4SConvertI32x4 => (4, O::F32SConvertI32),
        O::F32x4UConvertI32x4 => (4, O::F32UConvertI32),
        O::I32x4SConvertF32x4 => (4, O::I32SConvertSatF32),
        O::I32x4UConvertF32x4 => (4, O::I32UConvertSatF32),
        _ => return None,
    })
}

/// Which of two numbers is taken: the first when the comparison, of them or of them exchanged, holds.
fn choice(op: Bc) -> Option<(usize, Rep, Compare, bool)> {
    use Bc as O;
    Some(match op {
        O::I32x4MinS => (4, Rep::I32, Compare::Lt, false),
        O::I32x4MinU => (4, Rep::I32, Compare::LtU, false),
        O::I32x4MaxS => (4, Rep::I32, Compare::Lt, true),
        O::I32x4MaxU => (4, Rep::I32, Compare::LtU, true),
        _ => return None,
    })
}

/// A shift of every lane by one count.
fn shift(op: Bc) -> Option<(usize, Binary)> {
    use Bc as O;
    Some(match op {
        O::I32x4Shl => (4, Binary::Shl),
        O::I32x4ShrS => (4, Binary::Shr),
        O::I32x4ShrU => (4, Binary::ShrU),
        O::I64x2Shl => (2, Binary::Shl),
        O::I64x2ShrS => (2, Binary::Shr),
        O::I64x2ShrU => (2, Binary::ShrU),
        _ => return None,
    })
}

/// The registers a vector instruction reads and those it writes.
#[derive(Default)]
pub(super) struct Touched {
    pub reads: Vec<usize>,
    pub writes: Vec<usize>,
    /// It reads or writes memory 0.
    pub memory: bool,
}

impl<'e> WasmSource<'e> {
    /// The vector instruction at `w`, and its offset when it goes to memory 0.
    fn wide(&self, op: Bc, w: Insn) -> Option<(Bc, Option<u64>)> {
        let (op, offset) = match (op, self.f.code().constants.get(usize::from(w.b()))) {
            (Bc::MemLoad | Bc::MemStore, Some(Constant::MemArg(m))) => (m.op, (m.memory == 0).then_some(m.offset)),
            _ => (op, Some(w.b().into())),
        };
        (op.spec().ext() == Ext::V).then_some((op, offset))
    }

    /// What the instruction touches, if it is one on vectors.
    pub(super) fn touched(&self, op: Bc, w: Insn) -> Option<Touched> {
        use Bc as O;
        let (op, offset) = self.wide(op, w)?;
        let store = matches!(op, O::S128StoreMem | O::S128Store8Lane | O::S128Store16Lane | O::S128Store32Lane | O::S128Store64Lane);
        let lane = matches!(op, O::S128Load8Lane | O::S128Load16Lane | O::S128Load32Lane | O::S128Load64Lane);
        let load = lane || matches!(access(op), Some((_, false)));
        let replaces = matches!(op, O::I8x16ReplaceLane | O::I16x8ReplaceLane | O::I32x4ReplaceLane | O::I64x2ReplaceLane | O::F32x4ReplaceLane | O::F64x2ReplaceLane);
        let splat = matches!(op, O::I8x16Splat | O::I16x8Splat | O::I32x4Splat | O::I64x2Splat | O::F32x4Splat | O::F64x2Splat);
        let third = matches!(
            op,
            O::S128Select
                | O::F32x4Qfma
                | O::F32x4Qfms
                | O::F64x2Qfma
                | O::F64x2Qfms
                | O::I8x16RelaxedLaneSelect
                | O::I16x8RelaxedLaneSelect
                | O::I32x4RelaxedLaneSelect
                | O::I64x2RelaxedLaneSelect
                | O::I32x4DotI8x16I7x16AddS
                | O::I8x16Shuffle
        );
        let number = matches!(
            op,
            O::V128AnyTrue
                | O::I8x16AllTrue
                | O::I16x8AllTrue
                | O::I32x4AllTrue
                | O::I64x2AllTrue
                | O::I8x16BitMask
                | O::I16x8BitMask
                | O::I32x4BitMask
                | O::I64x2BitMask
                | O::I8x16ExtractLaneS
                | O::I8x16ExtractLaneU
                | O::I16x8ExtractLaneS
                | O::I16x8ExtractLaneU
                | O::I32x4ExtractLane
                | O::I64x2ExtractLane
                | O::F32x4ExtractLane
                | O::F64x2ExtractLane
        );
        let shifts = shift(op).is_some() || matches!(op, O::I8x16Shl | O::I8x16ShrS | O::I8x16ShrU | O::I16x8Shl | O::I16x8ShrS | O::I16x8ShrU);
        let [_, q, r] = op.spec().args();
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let mut t = Touched { memory: (store || load) && offset.is_some(), ..Touched::default() };
        let mut reads = |r: usize, n: usize| t.reads.extend((r..r + n).filter(|&r| r < self.n));
        if op != O::S128Const && q == Arg::Reg {
            reads(a, if store || load || replaces || splat { 1 } else { 2 });
        }
        if r == Arg::Reg && op.spec().fmt() == Fmt::R {
            reads(b, if shifts { 1 } else { 2 });
        }
        if store || lane || replaces || third {
            reads(d, 2);
        }
        if !store {
            t.writes.extend((d..d + if number { 1 } else { 2 }).filter(|&r| r < self.n));
        }
        Some(t)
    }

    /// The instruction on numbers, or by the interpreter; nothing when it is none on vectors.
    pub(super) fn vector(&self, h: &mut At<'_, 'e>, op: Bc, w: Insn) -> R<bool> {
        let (Some((real, offset)), Some(touched)) = (self.wide(op, w), self.touched(op, w)) else { return Ok(false) };
        let done = match access(real) {
            Some(what) => self.moved(h, what, w, offset)?,
            None => self.computed(h, real, w)?,
        };
        if !done {
            self.spill(h, touched.reads.iter().copied())?;
            self.interpret(h)?;
            self.unspill(h, touched.writes.into_iter())?;
        }
        Ok(true)
    }

    // ---- lanes ----

    fn vector_at(h: &mut At<'_, 'e>, r: usize) -> Wide {
        [Self::read(h, r, Rep::I64), Self::read(h, r + 1, Rep::I64)]
    }

    fn set_vector(h: &mut At<'_, 'e>, r: usize, v: Wide) {
        h.set(r, v[0]);
        h.set(r + 1, v[1]);
    }

    /// The two 32-bit numbers `v` was joined from, if it was.
    fn parts(h: &At<'_, 'e>, v: V) -> Option<[V; 2]> {
        let Op::Binary(Binary::Or, low, high) = h.graph().inst(v).op else { return None };
        let Op::Convert(Convert::Bits, low) = h.graph().inst(low).op else { return None };
        let Op::Binary(Binary::Shl, high, by) = h.graph().inst(high).op else { return None };
        let Op::Convert(Convert::Bits, high) = h.graph().inst(high).op else { return None };
        (Self::known(h, by) == Some(32) && [low, high].iter().all(|&x| Self::rep(h, x) == Rep::I32)).then_some([low, high])
    }

    /// Lane `i` of `n`, of type `rep`.
    fn lane(h: &mut At<'_, 'e>, v: Wide, n: usize, i: usize, rep: Rep) -> V {
        if n == 2 {
            return Self::cast(h, v[i], rep);
        }
        let half = v[i / 2];
        let x = match Self::parts(h, half) {
            Some(parts) => parts[i % 2],
            None if i % 2 == 0 => Self::cast(h, half, Rep::I32),
            None => {
                let by = Self::bits(h, Rep::I64, 32);
                let high = Self::binary(h, Binary::ShrU, half, by);
                Self::cast(h, high, Rep::I32)
            }
        };
        Self::cast(h, x, rep)
    }

    /// The vector of these two or four lanes.
    fn joined(h: &mut At<'_, 'e>, lanes: &[V]) -> R<Wide> {
        let quarters = |h: &mut At<'_, 'e>, low: V, high: V| {
            let [low, high] = [low, high].map(|x| {
                let x = Self::cast(h, x, Rep::I32);
                h.push(Op::Convert(Convert::Bits, x), Rep::I64)
            });
            let by = Self::bits(h, Rep::I64, 32);
            let high = Self::binary(h, Binary::Shl, high, by);
            Self::binary(h, Binary::Or, low, high)
        };
        match *lanes {
            [low, high] => Ok([low, high].map(|x| Self::cast(h, x, Rep::I64))),
            [a, b, c, d] => Ok([quarters(h, a, b), quarters(h, c, d)]),
            _ => Err("no such lanes".into()),
        }
    }

    /// All ones where `flag` holds.
    fn mask(h: &mut At<'_, 'e>, flag: V, rep: Rep) -> V {
        let (ones, none) = (Self::bits(h, rep, Self::narrow(rep, u64::MAX)), Self::bits(h, rep, 0));
        h.push(Op::Select(flag, ones, none), rep)
    }

    fn both(h: &mut At<'_, 'e>, v: Wide, mut f: impl FnMut(&mut At<'_, 'e>, V) -> V) -> Wide {
        v.map(|x| f(h, x))
    }

    fn pairs(h: &mut At<'_, 'e>, a: Wide, b: Wide, mut f: impl FnMut(&mut At<'_, 'e>, V, V) -> V) -> Wide {
        [f(h, a[0], b[0]), f(h, a[1], b[1])]
    }

    fn with(h: &mut At<'_, 'e>, op: Binary, v: V, k: u64) -> V {
        let k = Self::bits(h, Rep::I64, k);
        Self::binary(h, op, v, k)
    }

    /// Lanes of 8 or 16 bits with the sign bits `signs`, added or subtracted in one number: what the sign bits give is put in after.
    fn narrow_sum(h: &mut At<'_, 'e>, op: Binary, signs: u64, x: V, y: V) -> V {
        let differ = Self::binary(h, Binary::Xor, x, y);
        let (low, high) = if op == Binary::Add { (Self::with(h, Binary::And, x, !signs), differ) } else { (Self::with(h, Binary::Or, x, signs), Self::with(h, Binary::Xor, differ, signs)) };
        let y = Self::with(h, Binary::And, y, !signs);
        let sum = Self::binary(h, op, low, y);
        let high = Self::with(h, Binary::And, high, signs);
        Self::binary(h, Binary::Xor, sum, high)
    }

    /// The sign bits `signs` of the lanes of `x` that are zero.
    fn zeros(h: &mut At<'_, 'e>, signs: u64, x: V) -> V {
        let rest = Self::with(h, Binary::And, x, !signs);
        let rest = Self::with(h, Binary::Add, rest, !signs);
        let some = Self::binary(h, Binary::Or, rest, x);
        let some = Self::with(h, Binary::And, some, signs);
        Self::with(h, Binary::Xor, some, signs)
    }

    /// Whether this is one of those made of numbers here; then it is done.
    #[expect(clippy::too_many_lines, reason = "one arm per instruction")]
    fn computed(&self, h: &mut At<'_, 'e>, op: Bc, w: Insn) -> R<bool> {
        const BYTES: u64 = 0x8080_8080_8080_8080;
        const SHORTS: u64 = 0x8000_8000_8000_8000;
        use Bc as O;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        if let Some((n, by)) = by_lane(op) {
            let what = scalar(by).ok_or("no number")?;
            let x = Self::vector_at(h, a);
            let y = (by.spec().args()[2] == Arg::Reg).then(|| Self::vector_at(h, b));
            let mut lanes = Vec::with_capacity(n);
            for i in 0..n {
                let (x, y) = (Self::lane(h, x, n, i, what.0), y.map(|y| Self::lane(h, y, n, i, what.0)));
                let v = Self::compute(h, what, x, y)?;
                lanes.push(if what.1 == Rep::Bool { Self::mask(h, v, if n == 2 { Rep::I64 } else { Rep::I32 }) } else { v });
            }
            let v = Self::joined(h, &lanes)?;
            Self::set_vector(h, d, v);
            return Ok(true);
        }
        if let Some((n, rep, op, turned)) = choice(op) {
            let (x, y) = (Self::vector_at(h, a), Self::vector_at(h, b));
            let mut lanes = Vec::with_capacity(n);
            for i in 0..n {
                let (x, y) = (Self::lane(h, x, n, i, rep), Self::lane(h, y, n, i, rep));
                let first = if turned { Self::is(h, op, y, x) } else { Self::is(h, op, x, y) };
                lanes.push(h.push(Op::Select(first, x, y), rep));
            }
            let v = Self::joined(h, &lanes)?;
            Self::set_vector(h, d, v);
            return Ok(true);
        }
        if let Some((n, op)) = shift(op) {
            let rep = if n == 2 { Rep::I64 } else { Rep::I32 };
            let by = Self::read(h, b, Rep::I32);
            let by = Self::cast(h, by, rep);
            let x = Self::vector_at(h, a);
            let mut lanes = Vec::with_capacity(n);
            for i in 0..n {
                let x = Self::lane(h, x, n, i, rep);
                lanes.push(Self::binary(h, op, x, by));
            }
            let v = Self::joined(h, &lanes)?;
            Self::set_vector(h, d, v);
            return Ok(true);
        }
        let v = match op {
            O::S128Const => {
                let Some(&Constant::V128(k)) = self.f.code().constants.get(w.imm32() as usize) else { return Err("no constant".into()) };
                [k, k >> 64].map(|half| Self::bits(h, Rep::I64, u64::try_from(half & u128::from(u64::MAX)).unwrap_or(0)))
            }
            O::S128Not => {
                let x = Self::vector_at(h, a);
                Self::both(h, x, |h, x| Self::with(h, Binary::Xor, x, u64::MAX))
            }
            O::S128AndNot => {
                let (x, y) = (Self::vector_at(h, a), Self::vector_at(h, b));
                Self::pairs(h, x, y, |h, x, y| {
                    let y = Self::with(h, Binary::Xor, y, u64::MAX);
                    Self::binary(h, Binary::And, x, y)
                })
            }
            O::S128Select | O::I8x16RelaxedLaneSelect | O::I16x8RelaxedLaneSelect | O::I32x4RelaxedLaneSelect | O::I64x2RelaxedLaneSelect => {
                let (x, y, mask) = (Self::vector_at(h, a), Self::vector_at(h, b), Self::vector_at(h, d));
                let differ = Self::pairs(h, x, y, |h, x, y| Self::binary(h, Binary::Xor, x, y));
                let taken = Self::pairs(h, differ, mask, |h, x, m| Self::binary(h, Binary::And, x, m));
                Self::pairs(h, taken, y, |h, x, y| Self::binary(h, Binary::Xor, x, y))
            }
            O::I8x16Add | O::I8x16Sub | O::I16x8Add | O::I16x8Sub => {
                let signs = if matches!(op, O::I8x16Add | O::I8x16Sub) { BYTES } else { SHORTS };
                let by = if matches!(op, O::I8x16Add | O::I16x8Add) { Binary::Add } else { Binary::Sub };
                let (x, y) = (Self::vector_at(h, a), Self::vector_at(h, b));
                Self::pairs(h, x, y, |h, x, y| Self::narrow_sum(h, by, signs, x, y))
            }
            O::I8x16Eq | O::I8x16Ne | O::I16x8Eq | O::I16x8Ne => {
                let (signs, last) = if matches!(op, O::I8x16Eq | O::I8x16Ne) { (BYTES, 7) } else { (SHORTS, 15) };
                let (x, y) = (Self::vector_at(h, a), Self::vector_at(h, b));
                Self::pairs(h, x, y, |h, x, y| {
                    let differ = Self::binary(h, Binary::Xor, x, y);
                    let same = Self::zeros(h, signs, differ);
                    // From the sign bit of a lane to all of it
                    let low = Self::with(h, Binary::ShrU, same, last);
                    let rest = Self::binary(h, Binary::Sub, same, low);
                    let same = Self::binary(h, Binary::Or, same, rest);
                    if matches!(op, O::I8x16Ne | O::I16x8Ne) { Self::with(h, Binary::Xor, same, u64::MAX) } else { same }
                })
            }
            O::I32x4Neg | O::I64x2Neg | O::I32x4Abs | O::I64x2Abs => {
                let (n, rep) = if matches!(op, O::I32x4Neg | O::I32x4Abs) { (4, Rep::I32) } else { (2, Rep::I64) };
                let x = Self::vector_at(h, a);
                let mut lanes = Vec::with_capacity(n);
                for i in 0..n {
                    let (x, zero) = (Self::lane(h, x, n, i, rep), Self::bits(h, rep, 0));
                    let minus = Self::binary(h, Binary::Sub, zero, x);
                    lanes.push(if matches!(op, O::I32x4Neg | O::I64x2Neg) {
                        minus
                    } else {
                        let below = Self::is(h, Compare::Lt, x, zero);
                        h.push(Op::Select(below, minus, x), rep)
                    });
                }
                Self::joined(h, &lanes)?
            }
            O::I8x16Splat | O::I16x8Splat => {
                let (bits, every) = if op == O::I8x16Splat { (0xff, 0x0101_0101_0101_0101) } else { (0xffff, 0x0001_0001_0001_0001) };
                let x = Self::read(h, a, Rep::I64);
                let x = Self::with(h, Binary::And, x, bits);
                [Self::with(h, Binary::Mul, x, every); 2]
            }
            O::I32x4Splat | O::F32x4Splat => {
                let x = Self::read(h, a, Rep::I32);
                let v = Self::joined(h, &[x; 4])?;
                [v[0]; 2]
            }
            O::I64x2Splat | O::F64x2Splat => [Self::read(h, a, Rep::I64); 2],
            O::I32x4ReplaceLane | O::F32x4ReplaceLane => {
                let (v, x) = (Self::vector_at(h, d), Self::read(h, a, Rep::I32));
                let mut lanes = [x; 4];
                for (i, lane) in lanes.iter_mut().enumerate().filter(|&(i, _)| i != b) {
                    *lane = Self::lane(h, v, 4, i, Rep::I32);
                }
                Self::joined(h, &lanes)?
            }
            O::I64x2ReplaceLane | O::F64x2ReplaceLane => {
                let (mut v, x) = (Self::vector_at(h, d), Self::read(h, a, Rep::I64));
                *v.get_mut(b).ok_or("no such lane")? = x;
                v
            }
            O::I8x16Shuffle => {
                let Some(&Constant::V128(k)) = self.f.code().constants.get(b) else { return Err("no constant".into()) };
                let k = k.to_le_bytes();
                // Of whole 32-bit lanes only
                let whole = k.chunks(4).map(|c| (c[0] % 4 == 0 && c.iter().zip(0..).all(|(&x, i)| x == c[0] + i)).then_some(usize::from(c[0] / 4)));
                let Some(from) = whole.collect::<Option<Vec<_>>>() else { return Ok(false) };
                let (x, y) = (Self::vector_at(h, a), Self::vector_at(h, d));
                if let [i, i1, j, j1] = from[..]
                    && i % 2 == 0
                    && i1 == i + 1
                    && j % 2 == 0
                    && j1 == j + 1
                {
                    let halves = [x[0], x[1], y[0], y[1]];
                    [halves[i / 2], halves[j / 2]]
                } else {
                    let lanes: Vec<_> = from.into_iter().map(|i| Self::lane(h, if i < 4 { x } else { y }, 4, i % 4, Rep::I32)).collect();
                    Self::joined(h, &lanes)?
                }
            }
            _ => return self.reduced(h, op, d, a, b),
        };
        Self::set_vector(h, d, v);
        Ok(true)
    }

    /// As `computed`, for those that give a number.
    fn reduced(&self, h: &mut At<'_, 'e>, op: Bc, d: usize, a: usize, b: usize) -> R<bool> {
        const BYTES: u64 = 0x8080_8080_8080_8080;
        const SHORTS: u64 = 0x8000_8000_8000_8000;
        use Bc as O;
        if !matches!(
            op,
            O::V128AnyTrue
                | O::I8x16AllTrue
                | O::I16x8AllTrue
                | O::I32x4AllTrue
                | O::I64x2AllTrue
                | O::I8x16BitMask
                | O::I16x8BitMask
                | O::I32x4BitMask
                | O::I64x2BitMask
                | O::I8x16ExtractLaneS
                | O::I8x16ExtractLaneU
                | O::I16x8ExtractLaneS
                | O::I16x8ExtractLaneU
                | O::I32x4ExtractLane
                | O::I64x2ExtractLane
                | O::F32x4ExtractLane
                | O::F64x2ExtractLane
        ) {
            return Ok(false);
        }
        let x = Self::vector_at(h, a);
        let v = match op {
            O::V128AnyTrue => {
                let some = Self::binary(h, Binary::Or, x[0], x[1]);
                Self::is_not_zero(h, some)
            }
            O::I8x16AllTrue | O::I16x8AllTrue | O::I32x4AllTrue => {
                let signs = match op {
                    O::I8x16AllTrue => BYTES,
                    O::I16x8AllTrue => SHORTS,
                    _ => 0x8000_0000_8000_0000,
                };
                let [low, high] = Self::both(h, x, |h, x| Self::zeros(h, signs, x));
                let (any, none) = (Self::binary(h, Binary::Or, low, high), Self::bits(h, Rep::I64, 0));
                Self::is(h, Compare::Eq, any, none)
            }
            O::I64x2AllTrue => {
                let [low, high] = x.map(|x| Self::is_not_zero(h, x));
                let no = Self::bits(h, Rep::Bool, 0);
                h.push(Op::Select(low, high, no), Rep::Bool)
            }
            O::I8x16BitMask | O::I16x8BitMask | O::I32x4BitMask | O::I64x2BitMask => {
                // The sign bits as the lowest of their lanes, and by the product side by side at the top
                let (last, lowest, product, lanes) = match op {
                    O::I8x16BitMask => (7, 0x0101_0101_0101_0101, 0x0102_0408_1020_4080, 8),
                    O::I16x8BitMask => (15, 0x0001_0001_0001_0001, 0x1000_2000_4000_8000, 4),
                    O::I32x4BitMask => (31, 0x0000_0001_0000_0001, (1 << 62) | (1 << 31), 2),
                    _ => (63, 1, 1 << 63, 1),
                };
                let [low, high] = Self::both(h, x, |h, x| {
                    let x = Self::with(h, Binary::ShrU, x, last);
                    let x = Self::with(h, Binary::And, x, lowest);
                    let x = Self::with(h, Binary::Mul, x, product);
                    Self::with(h, Binary::ShrU, x, 64 - lanes)
                });
                let high = Self::with(h, Binary::Shl, high, lanes);
                let all = Self::binary(h, Binary::Or, low, high);
                Self::cast(h, all, Rep::I32)
            }
            O::I32x4ExtractLane | O::F32x4ExtractLane => Self::lane(h, x, 4, b % 4, Rep::I32),
            O::I64x2ExtractLane | O::F64x2ExtractLane => x[b % 2],
            _ => {
                let (bits, signed) = match op {
                    O::I8x16ExtractLaneS => (8, true),
                    O::I8x16ExtractLaneU => (8, false),
                    O::I16x8ExtractLaneS => (16, true),
                    _ => (16, false),
                };
                let in_half = 64 / bits;
                let (half, i) = (x[b / in_half % 2], (b % in_half * bits) as u64);
                let v = Self::with(h, Binary::ShrU, half, i);
                let v = Self::cast(h, v, Rep::I32);
                // The lane alone, by moving it to the top and back
                let by = Self::bits(h, Rep::I32, 32 - bits as u64);
                let v = Self::binary(h, Binary::Shl, v, by);
                Self::binary(h, if signed { Binary::Shr } else { Binary::ShrU }, v, by)
            }
        };
        Self::put(h, d, v);
        Ok(true)
    }

    // ---- memory ----

    /// Whether this is a load or a store done here; then it is done.
    fn moved(&self, h: &mut At<'_, 'e>, (what, store): (Moves, bool), w: Insn, offset: Option<u64>) -> R<bool> {
        let (Some(offset), true) = (offset, self.f.memory64.is_some()) else { return Ok(false) };
        let (d, a) = (usize::from(w.d()), usize::from(w.a()));
        let bytes = match what {
            Moves::All => 16,
            Moves::Splat(n) | Moves::Zero(n) => n,
            Moves::Pair(_) => 8,
            Moves::Other => return Ok(false),
        };
        let v = store.then(|| Self::vector_at(h, d));
        let (mut p, mut off) = self.address(h, a, offset, bytes)?;
        if off.checked_add(8).is_none() {
            p = Self::with(h, Binary::Add, p, u64::from(off.unsigned_abs()));
            off = 0;
        }
        if let Some([low, high]) = v {
            Self::store_word(h, p, off, low);
            Self::store_word(h, p, off + 8, high);
            return Ok(true);
        }
        let load = |h: &mut At<'_, 'e>, bytes: u8, off: i32| h.push(Op::Load(Access { bytes, signed: false, ..Access::WORD }, p, off), if bytes == 8 { Rep::I64 } else { Rep::I32 });
        let first = load(h, bytes.min(8), off);
        let v = match what {
            Moves::All => [first, load(h, 8, off + 8)],
            Moves::Splat(8) => [first; 2],
            Moves::Splat(4) => [Self::joined(h, &[first; 4])?[0]; 2],
            Moves::Splat(n) => {
                let x = Self::cast(h, first, Rep::I64);
                [Self::with(h, Binary::Mul, x, if n == 1 { 0x0101_0101_0101_0101 } else { 0x0001_0001_0001_0001 }); 2]
            }
            Moves::Pair(signed) => [0, 1].map(|i| {
                let x = Self::lane(h, [first; 2], 4, i, Rep::I32);
                h.push(Op::Convert(if signed { Convert::Sext } else { Convert::Bits }, x), Rep::I64)
            }),
            _ => [Self::cast(h, first, Rep::I64), Self::bits(h, Rep::I64, 0)],
        };
        Self::set_vector(h, d, v);
        Ok(true)
    }
}

/// What goes between a vector and memory.
#[derive(Clone, Copy)]
enum Moves {
    All,
    /// This many bytes, to every lane of that width.
    Splat(u8),
    /// This many bytes, and zeros above them.
    Zero(u8),
    /// Two 32-bit numbers as 64-bit ones, signed or not.
    Pair(bool),
    Other,
}

/// What a load or a store of a vector moves, and whether it is a store.
fn access(op: Bc) -> Option<(Moves, bool)> {
    use Bc as O;
    Some(match op {
        O::S128LoadMem => (Moves::All, false),
        O::S128StoreMem => (Moves::All, true),
        O::S128Load8Splat => (Moves::Splat(1), false),
        O::S128Load16Splat => (Moves::Splat(2), false),
        O::S128Load32Splat => (Moves::Splat(4), false),
        O::S128Load64Splat => (Moves::Splat(8), false),
        O::S128Load32Zero => (Moves::Zero(4), false),
        O::S128Load64Zero => (Moves::Zero(8), false),
        O::S128Load32x2S => (Moves::Pair(true), false),
        O::S128Load32x2U => (Moves::Pair(false), false),
        O::S128Load8x8S | O::S128Load8x8U | O::S128Load16x4S | O::S128Load16x4U => (Moves::Other, false),
        _ => return None,
    })
}
