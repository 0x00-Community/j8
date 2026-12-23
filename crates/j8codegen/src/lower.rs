//! A graph of machine-level nodes to an `llvm.func`: every node is an SSA value, a phi an argument of its block.
//! The nodes only JavaScript has are in `js.rs`.

mod js;
mod unit;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use j8bytecode::Op as Bc;
use j8ir::{Access, B, Graph, Op, Rep, Shared, V, scalar};
use mliruno::context::{BlockId, Ty, ValueId};
use mliruno::format::dialects::llvm::{FCmpPredicate, ICmpPredicate};

use crate::codegen::Generated;

use unit::{Binary, Convert, Laid, Unary};

pub use js::Host;
pub use unit::Unit;

type Lowering<T> = Result<T, String>;

/// A block to go to, with its arguments.
type Edge = (BlockId, Vec<ValueId>);

pub struct Lower<'g, 'c> {
    g: &'g Graph,
    /// What a JavaScript function runs against; WebAssembly's graphs name all they need.
    host: Option<&'g Host<'g>>,
    unit: Unit<'c>,
    /// The function's arguments, the context first.
    args: Vec<ValueId>,
    /// The first argument as a pointer.
    context: Option<ValueId>,
    /// The address of what the function has on the stack: a WebAssembly function's file, a native entry's frame.
    stack: Option<ValueId>,
    /// The value of each node so far.
    values: Vec<Option<ValueId>>,
    /// What came from other machine code as it came: an integer may have `INT_TAG`.
    passed: BTreeMap<V, ValueId>,
    /// Which nodes are read as words of the language: the others may stay as they were passed.
    plain: Vec<bool>,
    /// The nodes only exits read, which work them out themselves.
    late: BTreeSet<V>,
    /// The block of each block of the graph that is reached.
    blocks: Vec<Option<BlockId>>,
    /// The block of each exit.
    exits: Vec<BlockId>,
    /// The node being lowered.
    cur: V,
    /// The exits and helper calls so far.
    gen_: Generated,
}

impl<'g, 'c> Lower<'g, 'c> {
    fn new(g: &'g Graph, host: Option<&'g Host<'g>>, mut unit: Unit<'c>, name: &str, words: usize) -> Self {
        let args = unit.function(name, words);
        let context = args.first().map(|&c| unit.pointer(c));
        Lower {
            g,
            host,
            unit,
            args,
            context,
            stack: None,
            values: alloc::vec![None; g.insts.len()],
            passed: BTreeMap::new(),
            plain: Vec::new(),
            late: BTreeSet::new(),
            blocks: alloc::vec![None; g.blocks.len()],
            exits: Vec::new(),
            cur: 0,
            gen_: Generated::default(),
        }
    }

    /// Adds to `unit` the `llvm.func @name` of a WebAssembly function's graph, which takes `Graph::entry_regs` words and
    /// gives one.
    pub fn wasm(name: &str, g: &'g Graph, unit: Unit<'c>) -> Lowering<Unit<'c>> {
        let mut me = Lower::new(g, None, unit, name, g.entry_regs);
        if g.blocks.iter().flat_map(|b| &b.insts).any(|&v| matches!(g.op(v), Op::File(_))) {
            let words = i64::try_from(g.file).map_err(|_| "a file too large")?;
            me.stack = Some(me.unit.stack(words));
        }
        let order = me.fill()?;
        me.unit.lay_out(order);
        Ok(me.unit)
    }

    /// Lowers the blocks control can reach; how they lie: the entry first, those that leave last.
    ///
    /// They are lowered in another order, in which a value is there before its uses.
    fn fill(&mut self) -> Lowering<Vec<BlockId>> {
        let g = self.g;
        let entry = self.unit.laid();
        let order = self.dominators_first();
        for &b in &order {
            if b == 0 || self.passes(b) {
                continue;
            }
            let block = self.unit.block();
            self.blocks[b as usize] = Some(block);
            for v in self.phis(b) {
                self.values[v as usize] = Some(self.unit.argument(block, Self::ty(g.rep(v))?));
            }
        }
        let mut laid: Vec<Laid> = g.blocks.iter().map(|_| Laid::default()).collect();
        laid[0] = entry;
        for &b in &order {
            if b != 0 {
                let Some(block) = self.blocks[b as usize] else { continue };
                self.unit.start(block);
            }
            for &v in g.blocks[b as usize].insts.iter().filter(|&v| !self.late.contains(v)).collect::<Vec<_>>() {
                self.cur = v;
                self.node(b, v)?;
            }
            let more = self.unit.laid();
            laid[b as usize].hot.extend(more.hot);
            laid[b as usize].cold.extend(more.cold);
        }
        let mut out = Vec::new();
        for cold in [false, true] {
            for (_, laid) in g.blocks.iter().zip(&mut laid).filter(|(block, _)| block.cold == cold) {
                out.append(&mut laid.hot);
            }
        }
        for cold in [false, true] {
            for (_, laid) in g.blocks.iter().zip(&mut laid).filter(|(block, _)| block.cold == cold) {
                out.append(&mut laid.cold);
            }
        }
        Ok(out)
    }

    /// The blocks control can reach in reverse postorder.
    fn dominators_first(&self) -> Vec<B> {
        let mut seen = alloc::vec![false; self.g.blocks.len()];
        let mut out = Vec::new();
        let mut work = alloc::vec![(0, false)];
        while let Some((b, done)) = work.pop() {
            if done {
                out.push(b);
            } else if !core::mem::replace(&mut seen[b as usize], true) {
                work.push((b, true));
                work.extend(self.g.succs(b).into_iter().map(|s| (s, false)));
            }
        }
        out.reverse();
        out
    }

    /// Whether block `b` only goes on to another, so that what branches to it can go there.
    fn passes(&self, b: B) -> bool {
        let block = &self.g.blocks[b as usize];
        let [only] = block.insts[..] else { return false };
        let Op::Jump(_) = self.g.op(only) else { return false };
        // Both ways of a branch to one block with different arguments stay apart.
        let [p] = block.preds[..] else { return false };
        match self.g.blocks[p as usize].insts.last().map(|&v| self.g.op(v)) {
            Some(Op::Branch(_, x, y)) => self.beyond(*x) != self.beyond(*y),
            _ => false,
        }
    }

    /// Where a block that is only a jump goes; else the block.
    fn beyond(&self, b: B) -> B {
        match self.g.blocks[b as usize].insts[..] {
            [only] => match self.g.op(only) {
                Op::Jump(t) => *t,
                _ => b,
            },
            _ => b,
        }
    }

    fn phis(&self, b: B) -> impl Iterator<Item = V> + use<'g> {
        let g = self.g;
        g.blocks[b as usize].insts.iter().copied().filter(move |&v| matches!(g.op(v), Op::Phi(_)))
    }

    /// The successor `t` of block `from`, with the arguments it takes from there.
    fn edge(&mut self, from: B, t: B) -> Lowering<Edge> {
        let (from, t) = if self.passes(t) { (t, self.beyond(t)) } else { (from, t) };
        let block = self.blocks[t as usize].ok_or_else(|| format!("b{t} is not reached"))?;
        let mut phis = self.phis(t).peekable();
        if phis.peek().is_none() {
            return Ok((block, Vec::new()));
        }
        let at = self.g.blocks[t as usize].preds.iter().position(|&p| p == from).ok_or_else(|| format!("b{from} is not before b{t}"))?;
        let mut args = Vec::new();
        for phi in phis {
            let Op::Phi(ins) = self.g.op(phi) else { continue };
            let v = *ins.get(at).ok_or_else(|| format!("v{phi} has no value from b{from}"))?;
            args.push(self.typed(v, self.g.rep(phi))?);
        }
        Ok((block, args))
    }

    // ---- values ----

    fn value(&self, v: V) -> Lowering<ValueId> {
        let argument = match (self.g.op(v), self.host) {
            (op, Some(host)) => host.argument(op),
            (Op::Param(i), None) => Some(*i as usize),
            _ => None,
        };
        self.values[v as usize].or_else(|| self.args.get(argument?).copied()).ok_or_else(|| format!("v{v} has no value yet"))
    }

    fn define(&mut self, v: V, x: ValueId) {
        self.values[v as usize] = Some(x);
    }

    /// The context, a JavaScript or WebAssembly function's first argument.
    fn context(&self) -> ValueId {
        self.args[0]
    }

    fn stack(&self) -> Lowering<ValueId> {
        self.stack.ok_or_else(|| "a function with nothing on the stack".into())
    }

    fn ty(rep: Rep) -> Lowering<Ty> {
        Ok(match rep {
            Rep::I32 => Ty::I32,
            // A JavaScript value, and the address of an object or a context.
            Rep::I64 | Rep::Word | Rep::Ptr | Rep::Ctx => Ty::I64,
            Rep::F32 => Ty::F32,
            Rep::F64 => Ty::F64,
            Rep::Bool => Ty::I1,
            Rep::None => return Err("a node without a value where one is needed".into()),
        })
    }

    /// The integer type of the width of `rep`.
    fn integer(rep: Rep) -> Rep {
        match rep {
            Rep::F32 => Rep::I32,
            Rep::F64 => Rep::I64,
            r => r,
        }
    }

    /// An integer constant.
    #[expect(clippy::cast_possible_truncation, reason = "the low half is what is wanted")]
    fn int(&mut self, rep: Rep, bits: u64) -> ValueId {
        match rep {
            Rep::I32 => self.unit.int(32, (bits as u32).cast_signed().into()),
            _ => self.unit.int(64, bits.cast_signed()),
        }
    }

    /// A constant of a number type.
    fn constant(&mut self, rep: Rep, bits: u64) -> Lowering<ValueId> {
        let i = self.int(Self::integer(rep), bits);
        if matches!(rep, Rep::I32 | Rep::I64) {
            return Ok(i);
        }
        Ok(self.unit.convert(Convert::Bits, i, Self::ty(rep)?))
    }

    fn pointer(&mut self, base: ValueId, off: i32) -> ValueId {
        let base = match self.context {
            Some(context) if base == self.context() => context,
            _ => self.unit.pointer(base),
        };
        self.unit.offset(base, off)
    }

    // ---- nodes ----

    fn node(&mut self, b: B, v: V) -> Lowering<()> {
        let g = self.g;
        let rep = g.rep(v);
        let x = match g.op(v) {
            Op::Phi(_) => return Ok(()),
            Op::Param(_) if self.host.is_none() => return Ok(()),
            Op::Bits(k) => self.constant(rep, *k)?,
            Op::Cast(x) => self.cast(self.value(*x)?, g.rep(*x), rep)?,
            Op::Scalar(op, x, y) => self.scalar(*op, *x, *y)?,
            Op::Select(c, x, y) => {
                let (c, x, y) = (self.value(*c)?, self.value(*x)?, self.value(*y)?);
                self.unit.select(c, x, y)
            }
            Op::Load(access, p, off) => {
                let p = self.pointer(self.value(*p)?, *off);
                let (memory, ty) = (Self::memory(*access)?, Self::ty(access.rep)?);
                let x = self.unit.load(p, memory, false);
                if memory == ty { x } else { self.unit.convert(if access.signed { Convert::SExt } else { Convert::ZExt }, x, ty) }
            }
            Op::Charge(n) => {
                let budget = self.shared(Shared::BUDGET);
                let n = self.int(Rep::I64, u64::from(*n));
                let left = self.unit.binary(Binary::Sub, budget, n);
                self.set_shared(Shared::BUDGET, left);
                return Ok(());
            }
            Op::Budget => {
                let p = self.pointer(self.context(), Shared::BUDGET);
                self.unit.load(p, Ty::I64, true)
            }
            Op::Store(access, p, off, x) => {
                let (memory, ty) = (Self::memory(*access)?, Self::ty(access.rep)?);
                let mut x = self.value(*x)?;
                if memory != ty {
                    x = self.unit.convert(Convert::Trunc, x, memory);
                }
                let p = self.pointer(self.value(*p)?, *off);
                self.unit.store(x, p);
                return Ok(());
            }
            Op::File(i) => {
                let k = self.int(Rep::I64, u64::from(*i) * 8);
                self.unit.binary(Binary::Add, self.stack()?, k)
            }
            Op::CallAddress(f, args) => {
                let p = self.pointer(self.value(*f)?, 0);
                let args = args.iter().map(|a| self.value(*a)).collect::<Lowering<Vec<_>>>()?;
                self.unit.call(p, &args)
            }
            Op::Jump(t) => {
                let (t, args) = self.edge(b, *t)?;
                self.unit.br(t, args);
                return Ok(());
            }
            Op::Branch(c, x, y) => return self.branch(b, *c, *x, *y),
            Op::Exit(x) => {
                self.unit.ret(self.value(*x)?);
                return Ok(());
            }
            _ => return self.js_node(v),
        };
        self.define(v, x);
        Ok(())
    }

    /// The type of an access in memory.
    fn memory(access: Access) -> Lowering<Ty> {
        if access == (Access { signed: access.signed, ..Access::whole(access.rep) }) {
            return Self::ty(access.rep);
        }
        Ok(match access.bytes {
            1 => Ty::I8,
            2 => Ty::I16,
            4 => Ty::I32,
            n => return Err(format!("an access of {n} bytes")),
        })
    }

    /// The bits of `x` at another type.
    fn cast(&mut self, x: ValueId, from: Rep, to: Rep) -> Lowering<ValueId> {
        let (fi, ti) = (Self::integer(from), Self::integer(to));
        if fi == ti {
            return Ok(self.unit.convert(Convert::Bits, x, Self::ty(to)?));
        }
        let i = if from == fi { x } else { self.unit.convert(Convert::Bits, x, Self::ty(fi)?) };
        let op = match (fi, ti) {
            (Rep::I64, Rep::I32) => Convert::Trunc,
            (Rep::Bool, _) | (Rep::I32, Rep::I64) => Convert::ZExt,
            _ => return Err(format!("{from:?} as {to:?}")),
        };
        let i = self.unit.convert(op, i, Self::ty(ti)?);
        Ok(if to == ti { i } else { self.unit.convert(Convert::Bits, i, Self::ty(to)?) })
    }

    fn scalar(&mut self, op: Bc, x: V, y: Option<V>) -> Lowering<ValueId> {
        use Bc as O;
        let (_, to) = scalar(op).ok_or_else(|| format!("{op:?} is not a scalar instruction"))?;
        let from = self.g.rep(x);
        let a = self.value(x)?;
        let second = || y.ok_or_else(|| format!("{op:?} without a second operand")).and_then(|y| self.value(y));
        if let Some(name) = Self::binary(op) {
            let b = second()?;
            return Ok(self.unit.binary(name, a, b));
        }
        if let Some(p) = Self::int_predicate(op) {
            let b = second()?;
            return Ok(self.unit.icmp(p, a, b));
        }
        if let Some(p) = Self::float_predicate(op) {
            let b = second()?;
            return Ok(self.unit.fcmp(p, a, b));
        }
        if let Some(name) = Self::unary(op) {
            return Ok(self.unit.unary(name, a));
        }
        if let Some(name) = Self::conversion(op) {
            return Ok(self.unit.convert(name, a, Self::ty(to)?));
        }
        Ok(match op {
            O::Eqz | O::Eqz64 | O::RefIsNull => {
                let z = self.int(from, 0);
                self.unit.icmp(ICmpPredicate::Eq, a, z)
            }
            O::Shl32 | O::Shl64 | O::Sar32 | O::Sar64 | O::Shr32 | O::Shr64 => {
                let s = self.count(y, from, false)?;
                let name = match op {
                    O::Shl32 | O::Shl64 => Binary::Shl,
                    O::Sar32 | O::Sar64 => Binary::ShrS,
                    _ => Binary::ShrU,
                };
                self.unit.binary(name, a, s)
            }
            O::Rotl | O::Rotl64 | O::Rotr | O::Rotr64 => {
                let left = matches!(op, O::Rotl | O::Rotl64);
                let (l, r) = (self.count(y, from, !left)?, self.count(y, from, left)?);
                let l = self.unit.binary(Binary::Shl, a, l);
                let r = self.unit.binary(Binary::ShrU, a, r);
                self.unit.binary(Binary::Or, l, r)
            }
            O::Sext8 | O::Sext16 | O::Sext8To64 | O::Sext16To64 | O::Sext32To64 => {
                let n = match op {
                    O::Sext8 | O::Sext8To64 => Ty::I8,
                    O::Sext16 | O::Sext16To64 => Ty::I16,
                    _ => Ty::I32,
                };
                let x = self.unit.convert(Convert::Trunc, a, n);
                self.unit.convert(Convert::SExt, x, Self::ty(from)?)
            }
            O::FNeg | O::FAbs | O::FCopySign | O::F32Neg | O::F32Abs | O::F32CopySign => {
                let b = y.map(|y| self.value(y)).transpose()?;
                self.sign(op, from, a, b)?
            }
            O::Popcnt | O::Popcnt64 => self.popcount(a, from),
            O::I32SConvertSatF32 | O::I32SConvertSatF64 | O::I64SConvertSatF32 | O::I64SConvertSatF64 => self.saturate(a, from, to, true)?,
            O::I32UConvertSatF32 | O::I32UConvertSatF64 | O::I64UConvertSatF32 | O::I64UConvertSatF64 => self.saturate(a, from, to, false)?,
            _ => return Err(format!("{op:?} has no lowering")),
        })
    }

    fn binary(op: Bc) -> Option<Binary> {
        use Bc as O;
        Some(match op {
            O::Add32 | O::Add64 => Binary::Add,
            O::Sub32 | O::Sub64 => Binary::Sub,
            O::Mul32 | O::Mul64 => Binary::Mul,
            O::And32 | O::And64 => Binary::And,
            O::Or32 | O::Or64 => Binary::Or,
            O::Xor32 | O::Xor64 => Binary::Xor,
            O::DivS | O::DivS64 => Binary::DivS,
            O::DivU | O::DivU64 => Binary::DivU,
            O::RemS | O::RemS64 => Binary::RemS,
            O::RemU | O::RemU64 => Binary::RemU,
            O::FAdd | O::F32Add => Binary::FAdd,
            O::FSub | O::F32Sub => Binary::FSub,
            O::FMul | O::F32Mul => Binary::FMul,
            O::FDiv | O::F32Div => Binary::FDiv,
            O::FMin | O::F32Min => Binary::Minimum,
            O::FMax | O::F32Max => Binary::Maximum,
            _ => return None,
        })
    }

    fn int_predicate(op: Bc) -> Option<ICmpPredicate> {
        use Bc as O;
        Some(match op {
            O::Seq32 | O::Seq64 | O::RefEq => ICmpPredicate::Eq,
            O::Sne32 | O::Sne64 => ICmpPredicate::Ne,
            O::Slt32 | O::Slt64 => ICmpPredicate::Slt,
            O::SltU | O::SltU64 => ICmpPredicate::Ult,
            O::Sgt32 | O::Sgt64 => ICmpPredicate::Sgt,
            O::SgtU | O::SgtU64 => ICmpPredicate::Ugt,
            O::Sle32 | O::Sle64 => ICmpPredicate::Sle,
            O::SleU | O::SleU64 => ICmpPredicate::Ule,
            O::Sge32 | O::Sge64 => ICmpPredicate::Sge,
            O::SgeU | O::SgeU64 => ICmpPredicate::Uge,
            _ => return None,
        })
    }

    fn float_predicate(op: Bc) -> Option<FCmpPredicate> {
        use Bc as O;
        Some(match op {
            O::FEq | O::F32Eq => FCmpPredicate::Oeq,
            O::FNe | O::F32Ne => FCmpPredicate::Une,
            O::FLt | O::F32Lt => FCmpPredicate::Olt,
            O::FGt | O::F32Gt => FCmpPredicate::Ogt,
            O::FLe | O::F32Le => FCmpPredicate::Ole,
            O::FGe | O::F32Ge => FCmpPredicate::Oge,
            _ => return None,
        })
    }

    fn unary(op: Bc) -> Option<Unary> {
        use Bc as O;
        Some(match op {
            O::FSqrt | O::F32Sqrt => Unary::Sqrt,
            O::FCeil | O::F32Ceil => Unary::Ceil,
            O::FFloor | O::F32Floor => Unary::Floor,
            O::FTrunc | O::F32Trunc => Unary::Trunc,
            O::FNearest | O::F32Nearest => Unary::RoundEven,
            O::Clz | O::Clz64 => Unary::Clz,
            O::Ctz | O::Ctz64 => Unary::Ctz,
            _ => return None,
        })
    }

    fn conversion(op: Bc) -> Option<Convert> {
        use Bc as O;
        Some(match op {
            O::WrapI64 => Convert::Trunc,
            O::ExtendI32S => Convert::SExt,
            O::ExtendI32U => Convert::ZExt,
            O::F32SConvertI32 | O::F32SConvertI64 | O::F64SConvertI32 | O::F64SConvertI64 => Convert::SignedToFloat,
            O::F32UConvertI32 | O::F32UConvertI64 | O::F64UConvertI32 | O::F64UConvertI64 => Convert::UnsignedToFloat,
            O::F32ConvertF64 => Convert::FloatTrunc,
            O::F64ConvertF32 => Convert::FloatExt,
            O::I32SConvertF32 | O::I32SConvertF64 | O::I64SConvertF32 | O::I64SConvertF64 => Convert::FloatToSigned,
            O::I32UConvertF32 | O::I32UConvertF64 | O::I64UConvertF32 | O::I64UConvertF64 => Convert::FloatToUnsigned,
            O::I32ReinterpretF32 | O::F32ReinterpretI32 | O::I64ReinterpretF64 | O::F64ReinterpretI64 => Convert::Bits,
            _ => return None,
        })
    }

    /// The shift count `y`, or the width minus it, modulo the width.
    fn count(&mut self, y: Option<V>, rep: Rep, back: bool) -> Lowering<ValueId> {
        let y = y.ok_or("a shift without a count")?;
        let mask = if rep == Rep::I32 { 31 } else { 63 };
        if let Op::Bits(k) = self.g.op(y) {
            let k = if back { k.wrapping_neg() } else { *k };
            return Ok(self.int(rep, k & mask));
        }
        let mut s = self.value(y)?;
        if back {
            let z = self.int(rep, 0);
            s = self.unit.binary(Binary::Sub, z, s);
        }
        let m = self.int(rep, mask);
        Ok(self.unit.binary(Binary::And, s, m))
    }

    /// `neg`, `abs` and `copysign` on the bits: a NaN keeps its payload.
    fn sign(&mut self, op: Bc, rep: Rep, a: ValueId, b: Option<ValueId>) -> Lowering<ValueId> {
        let it = Self::integer(rep);
        let (f, i) = (Self::ty(rep)?, Self::ty(it)?);
        let sign = if it == Rep::I32 { 0x8000_0000 } else { 1 << 63 };
        let x = self.unit.convert(Convert::Bits, a, i);
        let bits = if matches!(op, Bc::FNeg | Bc::F32Neg) {
            let s = self.int(it, sign);
            self.unit.binary(Binary::Xor, x, s)
        } else {
            let m = self.int(it, !sign);
            let magnitude = self.unit.binary(Binary::And, x, m);
            if matches!(op, Bc::FAbs | Bc::F32Abs) {
                magnitude
            } else {
                let y = self.unit.convert(Convert::Bits, b.ok_or("a sign to copy from nothing")?, i);
                let s = self.int(it, sign);
                let s = self.unit.binary(Binary::And, y, s);
                self.unit.binary(Binary::Or, magnitude, s)
            }
        };
        Ok(self.unit.convert(Convert::Bits, bits, f))
    }

    /// The set bits of `x`, in a few shifts and masks: A64 has no scalar `cnt`.
    fn popcount(&mut self, x: ValueId, rep: Rep) -> ValueId {
        let one = self.int(rep, 1);
        let two = self.int(rep, 2);
        let four = self.int(rep, 4);
        let k1 = self.int(rep, 0x5555_5555_5555_5555);
        let k2 = self.int(rep, 0x3333_3333_3333_3333);
        let k4 = self.int(rep, 0x0F0F_0F0F_0F0F_0F0F);
        let ones = self.int(rep, 0x0101_0101_0101_0101);
        let top = self.int(rep, if rep == Rep::I32 { 24 } else { 56 });
        let s = self.unit.binary(Binary::ShrU, x, one);
        let s = self.unit.binary(Binary::And, s, k1);
        let x = self.unit.binary(Binary::Sub, x, s);
        let l = self.unit.binary(Binary::And, x, k2);
        let s = self.unit.binary(Binary::ShrU, x, two);
        let r = self.unit.binary(Binary::And, s, k2);
        let x = self.unit.binary(Binary::Add, l, r);
        let s = self.unit.binary(Binary::ShrU, x, four);
        let x = self.unit.binary(Binary::Add, x, s);
        let x = self.unit.binary(Binary::And, x, k4);
        let x = self.unit.binary(Binary::Mul, x, ones);
        self.unit.binary(Binary::ShrU, x, top)
    }

    /// The float `x` truncated to an integer: 0 for NaN and the nearest bound for what does not fit. It is clamped as
    /// a float first, so that the result is right however the conversion is selected.
    fn saturate(&mut self, x: ValueId, from: Rep, to: Rep, signed: bool) -> Lowering<ValueId> {
        let width: u32 = if to == Rep::I32 { 32 } else { 64 };
        let magnitude = if signed { width - 1 } else { width };
        // Both are exact in either float type.
        let high = 2f64.powi(magnitude.cast_signed());
        let min = if signed { -high } else { 0.0 };
        let single = from == Rep::F32;
        let bits = |v: f64| if single { u64::from((v as f32).to_bits()) } else { v.to_bits() };
        // The largest float below the bound.
        let max = if single { f64::from((high as f32).next_down()) } else { high.next_down() };
        let (zero, min, max) = (self.constant(from, 0)?, self.constant(from, bits(min))?, self.constant(from, bits(max))?);
        let nan = self.unit.fcmp(FCmpPredicate::Uno, x, x);
        let y = self.unit.select(nan, zero, x);
        let low = self.unit.fcmp(FCmpPredicate::Olt, y, min);
        let y = self.unit.select(low, min, y);
        let above = self.unit.fcmp(FCmpPredicate::Ogt, y, max);
        let r = self.unit.convert(if signed { Convert::FloatToSigned } else { Convert::FloatToUnsigned }, y, Self::ty(to)?);
        let top = self.int(to, u64::MAX >> (64 - magnitude));
        Ok(self.unit.select(above, top, r))
    }
}
