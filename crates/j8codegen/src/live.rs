use std::collections::{BTreeMap, HashMap};
use std::string::String;
use std::vec::Vec;

use std::format;

use mliruno::context::{Attribute, BlockId, FloatKind, IntBits, OpId, Type, ValueId};
use mliruno::format::SsaCfg;
use mliruno::format::dialects::llvm::{FCmpPredicate, ICmpPredicate};

use crate::compile::Error;

#[derive(Clone, Copy, Debug)]
pub struct Interval {
    pub value: ValueId,
    pub lo: u32,
    pub hi: u32,
    pub float: bool,
    pub across_call: bool,
}

impl Interval {
    const PSEUDO: [&str; 3] = [Template::HOLE, Template::SLOT, Template::JUMP];

    fn clobbers(ssa: &SsaCfg<'_>, op: OpId) -> bool {
        ssa.op(op).name() == "llvm.call" && !Attrs::get(ssa, op, "callee").as_ref().and_then(|a| Attrs::as_symbol(a).ok()).is_some_and(|c| Self::PSEUDO.iter().any(|p| c.starts_with(p)))
    }

    pub fn of(ssa: &SsaCfg<'_>, blocks: &[BlockId]) -> Result<Vec<Interval>, Error> {
        let mut index: HashMap<ValueId, u32> = HashMap::new();
        let mut values: Vec<ValueId> = Vec::new();
        let mut def: Vec<u32> = Vec::new();
        let mut used: Vec<u32> = Vec::new();
        let block_at: HashMap<BlockId, usize> = blocks.iter().enumerate().map(|(i, &b)| (b, i)).collect();
        let (mut start, mut end) = (std::vec![0u32; blocks.len()], std::vec![0u32; blocks.len()]);
        let mut calls = Vec::new();
        let mut uses: Vec<Vec<u32>> = std::vec![Vec::new(); blocks.len()];
        let mut defs: Vec<Vec<u32>> = std::vec![Vec::new(); blocks.len()];
        let mut succs: Vec<Vec<usize>> = std::vec![Vec::new(); blocks.len()];
        let mut pos = 0u32;
        let define = |v: ValueId, at: u32, index: &mut HashMap<ValueId, u32>, values: &mut Vec<ValueId>, def: &mut Vec<u32>, used: &mut Vec<u32>| -> u32 {
            let k = u32::try_from(values.len()).unwrap_or(u32::MAX);
            index.insert(v, k);
            values.push(v);
            def.push(at);
            used.push(at);
            k
        };
        for (bi, &b) in blocks.iter().enumerate() {
            start[bi] = pos;
            for &a in ssa.block(b).args() {
                let k = define(a, pos, &mut index, &mut values, &mut def, &mut used);
                defs[bi].push(k);
            }
            for op in ssa.block(b).ops() {
                pos += 1;
                for &r in ssa.op(op).results() {
                    let k = define(r, pos, &mut index, &mut values, &mut def, &mut used);
                    defs[bi].push(k);
                }
                if Self::clobbers(ssa, op) {
                    calls.push(pos);
                }
                succs[bi] = ssa.op(op).successors().iter().filter_map(|s| block_at.get(s).copied()).collect();
            }
            end[bi] = pos;
            pos += 1;
        }
        let mut seen = std::vec![u32::MAX; values.len()];
        for (bi, &b) in blocks.iter().enumerate() {
            let mut at = start[bi];
            for &k in &defs[bi] {
                seen[k as usize] = u32::try_from(bi).unwrap_or(u32::MAX);
            }
            for op in ssa.block(b).ops() {
                at += 1;
                for &v in ssa.op(op).operands() {
                    let k = *index.get(&v).ok_or_else(|| Error("a value defined outside the function".into()))?;
                    used[k as usize] = used[k as usize].max(at);
                    let local = seen[k as usize] == u32::try_from(bi).unwrap_or(u32::MAX) && def[k as usize] < at;
                    if !local {
                        uses[bi].push(k);
                    }
                }
            }
        }
        let n = values.len();
        let words = n.div_ceil(64);
        let bits = |list: &[u32]| {
            let mut w = std::vec![0u64; words];
            for &k in list {
                w[k as usize / 64] |= 1 << (k % 64);
            }
            w
        };
        let gen_: Vec<Vec<u64>> = uses.iter().map(|u| bits(u)).collect();
        let kill: Vec<Vec<u64>> = defs.iter().map(|d| bits(d)).collect();
        let mut live_in = std::vec![std::vec![0u64; words]; blocks.len()];
        let mut live_out = std::vec![std::vec![0u64; words]; blocks.len()];
        loop {
            let mut changed = false;
            for i in (0..blocks.len()).rev() {
                let mut out = std::vec![0u64; words];
                for &s in &succs[i] {
                    for (o, x) in out.iter_mut().zip(&live_in[s]) {
                        *o |= *x;
                    }
                }
                let inn: Vec<u64> = gen_[i].iter().zip(&out).zip(&kill[i]).map(|((g, o), k)| g | (o & !k)).collect();
                if out != live_out[i] || inn != live_in[i] {
                    changed = true;
                    live_out[i] = out;
                    live_in[i] = inn;
                }
            }
            if !changed {
                break;
            }
        }
        let (mut lo, mut hi): (Vec<u32>, Vec<u32>) = (def.clone(), def.iter().zip(&used).map(|(d, u)| (*d).max(*u)).collect());
        for i in 0..blocks.len() {
            for (wi, (&li, &lo_)) in live_in[i].iter().zip(&live_out[i]).enumerate() {
                let mut w = li;
                while w != 0 {
                    let k = wi * 64 + w.trailing_zeros() as usize;
                    w &= w - 1;
                    lo[k] = lo[k].min(start[i]);
                    hi[k] = hi[k].max(start[i]);
                }
                let mut w = lo_;
                while w != 0 {
                    let k = wi * 64 + w.trailing_zeros() as usize;
                    w &= w - 1;
                    hi[k] = hi[k].max(end[i]);
                }
            }
        }
        let mut out = Vec::with_capacity(n);
        for (k, &value) in values.iter().enumerate() {
            let float = matches!(ssa.value(value).ty(), Type::Float(FloatKind::F64));
            let first = calls.partition_point(|&c| c <= lo[k]);
            let across_call = calls.get(first).is_some_and(|&c| c < hi[k]);
            out.push(Interval { value, lo: lo[k], hi: hi[k], float, across_call });
        }
        out.sort_by_key(|iv| (iv.lo, iv.hi));
        Ok(out)
    }
}

pub struct Template;

impl Template {
    pub const SPILL_TOP: i32 = crate::asm::SAVED_END;
    pub const SPILL_WORDS: i32 = 16;
    pub const ATTR: &str = "stencil";
    pub const HOLE: &str = "hole.";
    pub const SLOT: &str = "slot.";
    pub const JUMP: &str = "jump.";

    pub fn callee(ssa: &SsaCfg<'_>, op: OpId) -> Option<String> {
        (ssa.op(op).name() == "llvm.call").then(|| Attrs::get(ssa, op, "callee").as_ref().and_then(|a| Attrs::as_symbol(a).ok().map(String::from))).flatten()
    }

    pub fn slots(ssa: &SsaCfg<'_>, f: OpId) -> Option<BTreeMap<ValueId, String>> {
        Attrs::get(ssa, f, Self::ATTR)?;
        let region = ssa.op(f).regions()[0];
        let frame = ssa.region(region).blocks().first().and_then(|b| ssa.block(*b).args().get(1).copied());
        let mut slots: BTreeMap<ValueId, String> = BTreeMap::new();
        for &b in ssa.region(region).blocks() {
            for op in ssa.block(b).ops() {
                let virt = match Self::callee(ssa, op) {
                    Some(c) if c.starts_with(Self::SLOT) => Some(c),
                    _ => match (ssa.op(op).name(), ssa.op(op).operands().first(), ssa.op(op).operands().get(1)) {
                        ("llvm.add", Some(&a), Some(o)) if Some(a) == frame => slots.get(o).cloned(),
                        ("llvm.add", Some(o), Some(&a)) if Some(a) == frame => slots.get(o).cloned(),
                        ("llvm.inttoptr", Some(a), _) => slots.get(a).cloned(),
                        _ => None,
                    },
                };
                if let (Some(name), Some(&r)) = (virt, ssa.op(op).results().first()) {
                    slots.insert(r, name);
                }
            }
        }
        Some(slots)
    }

    pub fn stencils(ssa: &SsaCfg<'_>) -> Vec<(String, OpId)> {
        let mut out = Vec::new();
        for f in Self::functions(ssa) {
            if Attrs::get(ssa, f, Self::ATTR).is_some()
                && let Some(name) = Attrs::name(ssa, f)
            {
                out.push((name, f));
            }
        }
        out
    }

    /// Every `llvm.func`, at the top or inside the `builtin.module`s there.
    pub fn functions(ssa: &SsaCfg<'_>) -> Vec<OpId> {
        let mut out = Vec::new();
        let mut blocks = std::vec![ssa.top()];
        while let Some(block) = blocks.pop() {
            for op in ssa.block(block).ops() {
                match ssa.op(op).name() {
                    "llvm.func" => out.push(op),
                    "builtin.module" => {
                        for &r in ssa.op(op).regions() {
                            blocks.extend(ssa.region(r).blocks().iter().rev());
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// `llvm.func @name(%ctx: i64, %fp: i64) attributes {stencil}`, in the generic form the parser takes.
    pub fn func(name: &str, body: &str) -> String {
        format!(
            "  \"llvm.func\"() <{{function_type = !llvm.func<void (i64, i64)>, sym_name = \"{name}\"}}> ({{\n  ^entry(%ctx: i64, %fp: i64):\n{body}    llvm.return\n  }}) {{{}}} : () -> ()\n",
            Self::ATTR
        )
    }

    /// `llvm.call @callee(args) : (tys) -> result`, generic; `result` is `None` for a call that returns nothing.
    pub fn call(callee: &str, args: &[&str], tys: &[&str], result: Option<&str>) -> String {
        let ret = result.unwrap_or("()");
        format!("\"llvm.call\"({}) <{{callee = @{callee}, operandSegmentSizes = array<i32: {}, 0>, op_bundle_sizes = array<i32>}}> : ({}) -> {ret}", args.join(", "), args.len(), tys.join(", "))
    }

    /// `llvm.icmp "p" a, b : ty`, generic.
    pub fn icmp(p: &str, a: &str, b: &str, ty: &str) -> String {
        format!("\"llvm.icmp\"({a}, {b}) <{{predicate = {} : i64}}> : ({ty}, {ty}) -> i1", Self::predicate(p, ICmpPredicate::NAMES))
    }

    /// `llvm.fcmp "p" a, b : f64`, generic.
    pub fn fcmp(p: &str, a: &str, b: &str) -> String {
        format!("\"llvm.fcmp\"({a}, {b}) <{{predicate = {} : i64}}> : (f64, f64) -> i1", Self::predicate(p, FCmpPredicate::NAMES))
    }

    fn predicate(p: &str, names: &[&str]) -> usize {
        names.iter().position(|n| *n == p).unwrap_or_else(|| panic!("no predicate {p}"))
    }
}

pub trait Predicate: Sized + Copy + 'static {
    const ALL: &'static [Self];
    /// The names in the same order, as the custom form writes them.
    const NAMES: &'static [&'static str];

    /// The predicate an `llvm.icmp` / `llvm.fcmp` carries.
    fn at(ssa: &SsaCfg<'_>, op: OpId) -> Result<Self, Error> {
        match Attrs::get(ssa, op, "predicate") {
            Some(a @ Attribute::Int { .. }) => Self::of(Attrs::as_int(&a)?),
            _ => Err(Error(format!("{} without a predicate", ssa.op(op).name()))),
        }
    }

    fn of(i: i64) -> Result<Self, Error> {
        usize::try_from(i).ok().and_then(|i| Self::ALL.get(i)).copied().ok_or_else(|| Error(format!("predicate {i} out of range")))
    }
}

impl Predicate for ICmpPredicate {
    const ALL: &'static [Self] = &[
        ICmpPredicate::Eq,
        ICmpPredicate::Ne,
        ICmpPredicate::Slt,
        ICmpPredicate::Sle,
        ICmpPredicate::Sgt,
        ICmpPredicate::Sge,
        ICmpPredicate::Ult,
        ICmpPredicate::Ule,
        ICmpPredicate::Ugt,
        ICmpPredicate::Uge,
    ];
    const NAMES: &'static [&'static str] = &["eq", "ne", "slt", "sle", "sgt", "sge", "ult", "ule", "ugt", "uge"];
}

impl Predicate for FCmpPredicate {
    const ALL: &'static [Self] = &[
        FCmpPredicate::False,
        FCmpPredicate::Oeq,
        FCmpPredicate::Ogt,
        FCmpPredicate::Oge,
        FCmpPredicate::Olt,
        FCmpPredicate::Ole,
        FCmpPredicate::One,
        FCmpPredicate::Ord,
        FCmpPredicate::Ueq,
        FCmpPredicate::Ugt,
        FCmpPredicate::Uge,
        FCmpPredicate::Ult,
        FCmpPredicate::Ule,
        FCmpPredicate::Une,
        FCmpPredicate::Uno,
        FCmpPredicate::True,
    ];
    const NAMES: &'static [&'static str] = &["false", "oeq", "ogt", "oge", "olt", "ole", "one", "ord", "ueq", "ugt", "uge", "ult", "ule", "une", "uno", "true"];
}

/// Reading an op's properties and attributes, and the few types the backends tell apart.
pub struct Attrs;

impl Attrs {
    /// A property or a discardable attribute by name.
    pub fn get<'a>(ssa: &SsaCfg<'a>, op: OpId, name: &str) -> Option<Attribute<'a>> {
        ssa.op(op).data().prop_or_attr(ssa.interners(), name).cloned()
    }

    /// An `llvm.func`'s `sym_name`.
    pub fn name(ssa: &SsaCfg<'_>, f: OpId) -> Option<String> {
        match Self::get(ssa, f, "sym_name") {
            Some(Attribute::Str { lit, .. }) => Some(String::from(&*lit)),
            _ => None,
        }
    }

    pub fn as_int(a: &Attribute<'_>) -> Result<i64, Error> {
        match a {
            Attribute::Int { value, .. } => value.value().and_then(|v| i64::try_from(v).ok()).ok_or_else(|| Error(format!("{value:?} does not fit 64 bits"))),
            Attribute::Bool(b) => Ok(i64::from(*b)),
            a => Err(Error(format!("{a:?} is not an integer"))),
        }
    }

    /// The bits of an `llvm.mlir.constant`: an integer of up to 64 bits, or a float as its 64-bit pattern.
    pub fn bits(a: &Attribute<'_>) -> Result<u64, Error> {
        match a {
            Attribute::Float { value, .. } => value.to_f64().map(f64::to_bits).ok_or_else(|| Error(format!("bad float {value:?}"))),
            Attribute::Int { value: IntBits::Big(v), .. } if v.width <= 64 => v.as_u64().ok_or_else(|| Error(format!("bad integer {v:?}"))),
            a => Self::as_int(a).map(i64::cast_unsigned),
        }
    }

    pub fn as_symbol<'s>(a: &'s Attribute<'_>) -> Result<&'s str, Error> {
        match a {
            Attribute::SymbolRef(path) if path.len() == 1 => Ok(&path[0]),
            a => Err(Error(format!("{a:?} is not a symbol"))),
        }
    }

    /// `!llvm.ptr` (any address space).
    pub fn is_ptr(t: &Type<'_>) -> bool {
        matches!(t, Type::Extended(e) if &*e.name == "llvm.ptr")
    }
}
