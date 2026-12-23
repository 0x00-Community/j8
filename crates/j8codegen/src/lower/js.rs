//! The nodes of a JavaScript function's graph: speculation, values and the runtime.
//!
//! A check that fails goes to an exit: a block at the end of the function that leaves its number in `Shared::exit`. The
//! values of its frame state are then stored in `Shared::buf` and the runtime is called, which rebuilds the
//! interpreter's frames. There are as many exits as checks and each has all that is live, so they share that code: the
//! values are stored in one order, the newest first, and exits that agree on the older ones go on together (`Saves`). No collection runs below machine
//! code, so nothing says where values are at a call.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::vec::Vec;

use j8framework::{Layout, Value, ValueBits};
use j8ir::{ARGS_WORDS, B, BUF_WORDS, Cond, Element, FloatOp, Fs, Graph, Helper, INT_TAG, IntOp, Kind, OBJECT_TAG, Op, Rep, STRING_TAG, Shared, Slot, V};

use mliruno::context::{BlockId, Ty, ValueId};
use mliruno::format::dialects::llvm::{FCmpPredicate, ICmpPredicate};

use super::unit::{Binary, Convert, Unit};
use super::{Lower, Lowering};
use crate::codegen::{Exit, Generated, RETURNED, Reason};

/// What a JavaScript function's machine code is compiled against.
pub struct Host<'a> {
    pub kind: Kind,
    /// The runtime's functions, by address: `deopt(ctx, frame)`, `poll(ctx)`, `helper(ctx, id, a, b, c, d)`, `alloc`, which is it for
    /// `Helper::Alloc`, `store(ctx, cell, word)`, through the collector's barrier, and
    /// `enter(ctx, frame)`, called when the frame is below `Shared::stack_floor`: not 0 when it is too deep.
    pub deopt: u64,
    pub poll: u64,
    pub helper: u64,
    pub alloc: u64,
    pub store: u64,
    pub enter: u64,
    /// The cache of each `Op::Global`: an epoch and a value.
    pub globals: &'a [u64],
    /// Where to call each target of `Op::CallJit`.
    pub targets: &'a [u64],
    /// The number of the first exit and of the first helper call.
    pub first: u64,
}

impl Host<'_> {
    /// The most arguments `Op::CallJit` passes; the callee takes the context, itself, `this` and these.
    const ARGS: usize = 3;
    /// The operands `helper` takes in registers.
    const HELPER_ARGS: usize = 4;

    fn native(&self) -> bool {
        matches!(self.kind, Kind::Native(_))
    }

    /// The words the function takes: a native entry the context, the callee, `this` and the arguments; the others the
    /// context, the frame's window and its header.
    fn words(&self) -> usize {
        if self.native() { 3 + Self::ARGS } else { 3 }
    }

    /// The argument an entry value arrives in.
    pub(super) fn argument(&self, op: &Op) -> Option<usize> {
        match op {
            Op::Callee if self.native() => Some(1),
            Op::Param(i) if self.native() => Some(2 + (*i as usize).min(Self::ARGS)),
            _ => None,
        }
    }
}

/// The values the exits store, as a tree: a path from the root is the values of some exit from its oldest on, each in the
/// word of its depth.
#[derive(Default)]
struct Saves {
    nodes: Vec<Save>,
    find: BTreeMap<(Option<usize>, V), usize>,
}

struct Save {
    value: V,
    slot: usize,
    older: Option<usize>,
    /// How many ways lead here: the exits whose newest value this is and the next newer values.
    ways: usize,
}

impl Saves {
    /// Adds an exit that stores `values`, oldest first; its newest.
    fn add(&mut self, values: &[V]) -> Option<usize> {
        let mut at = None;
        for (slot, &value) in values.iter().enumerate() {
            let nodes = &mut self.nodes;
            let node = *self.find.entry((at, value)).or_insert_with(|| {
                if let Some(older) = at {
                    let older: &mut Save = &mut nodes[older];
                    older.ways += 1;
                }
                nodes.push(Save { value, slot, older: at, ways: 0 });
                nodes.len() - 1
            });
            at = Some(node);
        }
        if let Some(newest) = at {
            self.nodes[newest].ways += 1;
            self.ends(newest);
        }
        at
    }

    /// An exit goes to `node` by name.
    fn ends(&mut self, node: usize) {
        self.nodes[node].ways = self.nodes[node].ways.max(2);
    }

    /// The blocks: the value each starts with, and that one and the older ones only it leads to.
    fn blocks(&self) -> impl Iterator<Item = (usize, impl Iterator<Item = usize>)> {
        let first = |n: &usize| self.nodes[*n].ways != 1;
        (0..self.nodes.len()).filter(first).map(move |n| {
            let older = core::iter::successors(self.nodes[n].older, |&m| self.nodes[m].older).take_while(move |m| !first(m));
            (n, core::iter::once(n).chain(older))
        })
    }
}

impl<'g, 'c> Lower<'g, 'c> {
    /// Adds to `unit` the `llvm.func @name` of a JavaScript function's graph; its exits and helper calls (with no code yet).
    pub fn js(name: &str, g: &'g Graph, host: &'g Host<'g>, unit: Unit<'c>) -> Lowering<(Unit<'c>, Generated)> {
        let mut me = Lower::new(g, Some(host), unit, name, host.words());
        if host.native() {
            me.stack = Some(me.unit.stack(1));
        }
        me.plain = me.read_as_words();
        me.late = me.read_by_exits();
        let mut order = me.fill()?;
        me.leave(host)?;
        order.extend(me.unit.laid().hot);
        me.unit.lay_out(order);
        Ok((me.unit, me.gen_))
    }

    fn host(&self) -> Lowering<&'g Host<'g>> {
        self.host.ok_or_else(|| "a node of JavaScript in a WebAssembly function".into())
    }

    // ---- types ----

    /// `v` as a 64-bit word: a number as its bits (an `i32` sign-extended), a flag as 0 / 1.
    fn word(&mut self, v: V) -> Lowering<ValueId> {
        let x = self.value(v)?;
        let op = match self.g.rep(v) {
            Rep::I32 => Convert::SExt,
            Rep::Bool => Convert::ZExt,
            Rep::F64 => Convert::Bits,
            _ => return Ok(x),
        };
        Ok(self.unit.convert(op, x, Ty::I64))
    }

    fn i32(&mut self, v: V) -> Lowering<ValueId> {
        let (op, x) = match self.g.rep(v) {
            Rep::I32 => return self.value(v),
            Rep::Bool => (Convert::ZExt, self.value(v)?),
            _ => (Convert::Trunc, self.word(v)?),
        };
        Ok(self.unit.convert(op, x, Ty::I32))
    }

    fn f64(&mut self, v: V) -> Lowering<ValueId> {
        let (op, x) = match self.g.rep(v) {
            Rep::F64 => return self.value(v),
            Rep::I32 => (Convert::SignedToFloat, self.value(v)?),
            _ => (Convert::Bits, self.word(v)?),
        };
        Ok(self.unit.convert(op, x, Ty::F64))
    }

    fn flag(&mut self, v: V) -> Lowering<ValueId> {
        if self.g.rep(v) == Rep::Bool {
            return self.value(v);
        }
        let w = self.word(v)?;
        Ok(self.icmp64(ICmpPredicate::Ne, w, 0))
    }

    /// `v` where a value of type `rep` is wanted.
    pub(super) fn typed(&mut self, v: V, rep: Rep) -> Lowering<ValueId> {
        match rep {
            _ if self.g.rep(v) == rep => self.value(v),
            Rep::I32 => self.i32(v),
            Rep::F64 => self.f64(v),
            Rep::Bool => self.flag(v),
            _ => self.word(v),
        }
    }

    /// `v` as a JavaScript value.
    fn boxed(&mut self, v: V) -> Lowering<ValueId> {
        match self.g.rep(v) {
            Rep::I32 => {
                let f = self.f64(v)?;
                Ok(self.bits(f))
            }
            Rep::Bool => {
                let w = self.word(v)?;
                Ok(self.plus(w, ValueBits::FALSE))
            }
            _ => self.word(v),
        }
    }

    /// The bits of the float `f`.
    fn bits(&mut self, f: ValueId) -> ValueId {
        self.unit.convert(Convert::Bits, f, Ty::I64)
    }

    fn plus(&mut self, w: ValueId, k: u64) -> ValueId {
        let k = self.int(Rep::I64, k);
        self.unit.binary(Binary::Add, w, k)
    }

    // ---- what machine code passes to machine code ----

    /// Which nodes something reads that takes no `INT_TAG`.
    fn read_as_words(&self) -> Vec<bool> {
        let mut plain = alloc::vec![false; self.g.insts.len()];
        let mut inputs = Vec::new();
        for &v in self.g.blocks.iter().flat_map(|b| &b.insts) {
            let op = self.g.op(v);
            match op {
                Op::UnboxInt(..) | Op::CheckObject(..) | Op::CheckString(..) | Op::CallJit(..) => continue,
                Op::Return(..) if self.host.is_some_and(Host::native) => continue,
                _ => op.inputs(&mut inputs),
            }
            for &x in &inputs {
                plain[x as usize] = true;
            }
        }
        plain
    }

    /// What can be worked out again at an exit and nothing else reads: the callee's environment, addresses.
    fn read_by_exits(&self) -> BTreeSet<V> {
        let insts = || self.g.blocks.iter().flat_map(|b| &b.insts).copied();
        let mut late = BTreeSet::new();
        // What calls a function and its environment stay the same as long as it lives
        let mut callee = BTreeSet::new();
        for v in insts() {
            let own = match *self.g.op(v) {
                Op::CheckObject(x, _) => self.host.is_some_and(Host::native) && matches!(self.g.op(x), Op::Callee),
                Op::LoadPtr(x, off) => callee.contains(&x) && usize::try_from(off) == Ok(Layout::OBJECT_CALL),
                Op::LoadRaw(x, off) => callee.contains(&x) && usize::try_from(off) == Ok(Layout::FAST_CLOSURE + Layout::CLOSURE_ENV),
                _ => false,
            };
            if own {
                callee.insert(v);
            }
            if own || matches!(self.g.op(v), Op::Untag(_)) {
                late.insert(v);
            }
        }
        let mut inputs = Vec::new();
        loop {
            let before = late.len();
            for v in insts() {
                if !late.contains(&v) {
                    self.g.op(v).inputs(&mut inputs);
                    for x in &inputs {
                        late.remove(x);
                    }
                }
            }
            if late.len() == before {
                return late;
            }
        }
    }

    /// The word an exit keeps of `v`.
    fn saved(&mut self, v: V) -> Lowering<ValueId> {
        if !self.late.contains(&v) {
            return self.word(v);
        }
        match *self.g.op(v) {
            Op::Untag(x) | Op::CheckObject(x, _) => {
                let x = self.saved(x)?;
                Ok(self.untag(x))
            }
            Op::LoadPtr(x, off) => {
                let x = self.saved(x)?;
                let w = self.load_at(x, off, Ty::I64);
                Ok(self.untag(w))
            }
            Op::LoadRaw(x, off) => {
                let x = self.saved(x)?;
                Ok(self.load_at(x, off, Ty::I64))
            }
            _ => Err("a node no exit can work out".into()),
        }
    }

    /// The word `w` that machine code passed is `v`.
    fn define_passed(&mut self, v: V, w: ValueId) {
        self.passed.insert(v, w);
        let word = if self.plain[v as usize] {
            let int = self.is_int(w);
            let i = self.unit.convert(Convert::Trunc, w, Ty::I32);
            let f = self.unit.convert(Convert::SignedToFloat, i, Ty::F64);
            let f = self.bits(f);
            self.unit.select(int, f, w)
        } else {
            w
        };
        self.define(v, word);
    }

    fn is_int(&mut self, w: ValueId) -> ValueId {
        let tag = self.tag(w);
        self.icmp64(ICmpPredicate::Eq, tag, INT_TAG >> ValueBits::TAG_SHIFT)
    }

    /// `v` as machine code passes it on.
    fn pass(&mut self, v: V) -> Lowering<ValueId> {
        let v = if let Op::BoxInt(x) = *self.g.op(v) { x } else { v };
        if let Some(&w) = self.passed.get(&v) {
            return Ok(w);
        }
        if self.g.rep(v) != Rep::I32 {
            return self.boxed(v);
        }
        let i = self.value(v)?;
        let w = self.unit.convert(Convert::ZExt, i, Ty::I64);
        let tag = self.int(Rep::I64, INT_TAG);
        Ok(self.unit.binary(Binary::Or, w, tag))
    }

    /// `v`, when it is a value, is the word `w`.
    fn define_word(&mut self, v: V, w: ValueId) {
        let x = match self.g.rep(v) {
            Rep::None => return,
            Rep::F64 => self.unit.convert(Convert::Bits, w, Ty::F64),
            Rep::I32 => self.unit.convert(Convert::Trunc, w, Ty::I32),
            Rep::Bool => self.icmp64(ICmpPredicate::Ne, w, 0),
            _ => w,
        };
        self.define(v, x);
    }

    /// `v` is the `i1` `c`.
    fn define_flag(&mut self, v: V, c: ValueId) {
        if self.g.rep(v) == Rep::Bool {
            return self.define(v, c);
        }
        let w = self.unit.convert(Convert::ZExt, c, Ty::I64);
        self.define_word(v, w);
    }

    // ---- shorthands ----

    /// Has `f` write blocks out of the way of the hot ones.
    fn aside(&mut self, f: impl FnOnce(&mut Self) -> Lowering<()>) -> Lowering<()> {
        let was = self.unit.set_aside(true);
        let r = f(self);
        self.unit.set_aside(was);
        r
    }

    /// Goes on to `stay` unless `c`, which is rare: the first way of a branch is the one that lies next to it.
    fn unless(&mut self, c: ValueId, rare: BlockId, stay: BlockId) {
        match self.unit.inverse(c) {
            Some(c) => self.split(c, stay, rare),
            None => self.split(c, rare, stay),
        }
    }

    /// Goes to `yes` when `c` is set, else to `no`.
    fn split(&mut self, c: ValueId, yes: BlockId, no: BlockId) {
        self.unit.cond_br(c, (yes, Vec::new()), (no, Vec::new()));
    }

    fn icmp64(&mut self, p: ICmpPredicate, a: ValueId, b: u64) -> ValueId {
        let k = self.int(Rep::I64, b);
        self.unit.icmp(p, a, k)
    }

    fn icmp32(&mut self, p: ICmpPredicate, a: ValueId, b: i32) -> ValueId {
        let k = self.int(Rep::I32, u64::from(b.cast_unsigned()));
        self.unit.icmp(p, a, k)
    }

    fn load_at(&mut self, base: ValueId, off: i32, ty: Ty) -> ValueId {
        let p = self.pointer(base, off);
        self.unit.load(p, ty, false)
    }

    fn load(&mut self, base: ValueId, off: usize, ty: Ty) -> Lowering<ValueId> {
        let off = i32::try_from(off).map_err(|_| "an offset out of range")?;
        Ok(self.load_at(base, off, ty))
    }

    pub(super) fn shared(&mut self, field: i32) -> ValueId {
        self.load_at(self.context(), field, Ty::I64)
    }

    pub(super) fn set_shared(&mut self, field: i32, w: ValueId) {
        let p = self.pointer(self.context(), field);
        self.unit.store(w, p);
    }

    fn untag(&mut self, x: ValueId) -> ValueId {
        let m = self.int(Rep::I64, ValueBits::PAYLOAD);
        self.unit.binary(Binary::And, x, m)
    }

    /// A call of the function at `address`.
    fn call(&mut self, address: u64, args: &[ValueId]) -> ValueId {
        let f = self.int(Rep::I64, address);
        let p = self.pointer(f, 0);
        self.unit.call(p, args)
    }

    // ---- exits ----

    fn exit(&mut self, fs: Fs, reason: Reason) -> BlockId {
        let hint = self.g.hoisted.iter().find(|(v, _)| *v == self.cur).map(|(_, f)| *f);
        let exits = &mut self.gen_.exits;
        if let Some(i) = exits.iter().position(|e| e.fs == fs && e.reason == reason && e.hint == hint) {
            return self.exits[i];
        }
        exits.push(Exit { fs, reason, op: self.cur, hint });
        let block = self.unit.block();
        self.exits.push(block);
        block
    }

    /// Goes to an exit when the `i1` `c` is set.
    fn exit_if(&mut self, c: ValueId, fs: Fs, reason: Reason) {
        let exit = self.exit(fs, reason);
        let stay = self.unit.block();
        self.unless(c, exit, stay);
        self.unit.start(stay);
    }

    /// Exits when a callback left an exception.
    fn pending(&mut self, fs: Fs) {
        let p = self.shared(Shared::PENDING);
        let threw = self.icmp64(ICmpPredicate::Ne, p, 0);
        self.exit_if(threw, fs, Reason::Throw);
    }

    /// The blocks of the exits, of what they store, and the one that leaves.
    fn leave(&mut self, host: &Host<'_>) -> Lowering<()> {
        if self.gen_.exits.is_empty() {
            return Ok(());
        }
        let mut saves = Saves::default();
        let mut newest = Vec::new();
        for i in 0..self.gen_.exits.len() {
            let mut values = self.state_values(self.gen_.exits[i].fs);
            values.retain(|&v| self.g.rep(v) != Rep::None && !matches!(self.g.op(v), Op::I32(_) | Op::F64(_) | Op::Word(_)));
            values.sort_unstable();
            values.dedup();
            if values.len() > BUF_WORDS {
                return Err("a frame state with too many values".into());
            }
            newest.push(saves.add(&values));
            self.gen_.values.push(values.into_iter().zip(0..).collect());
        }
        // The block that stores a value of `Saves` and the older ones; the one that leaves when there are none
        let stores: BTreeMap<usize, BlockId> = saves.blocks().map(|(n, _)| (n, self.unit.block())).collect();
        let leave = self.unit.block();
        let save = |at: Option<usize>| at.map_or(Ok(leave), |n| stores.get(&n).copied().ok_or("values that no block stores"));
        for (i, at) in newest.into_iter().enumerate() {
            self.unit.start(self.exits[i]);
            let id = self.int(Rep::I64, host.first + i as u64);
            self.set_shared(Shared::EXIT, id);
            self.unit.br(save(at)?, Vec::new());
        }
        for (first, run) in saves.blocks() {
            self.unit.start(save(Some(first))?);
            let mut next = None;
            for n in run {
                let node = &saves.nodes[n];
                let w = self.saved(node.value)?;
                self.set_shared(Shared::BUF + Self::words(node.slot)?, w);
                next = node.older;
            }
            self.unit.br(save(next)?, Vec::new());
        }
        self.unit.start(leave);
        let frame = if host.native() { self.stack()? } else { self.int(Rep::I64, 0) };
        let r = self.call(host.deopt, &[self.context(), frame]);
        self.unit.ret(r);
        Ok(())
    }

    fn words(n: usize) -> Lowering<i32> {
        i32::try_from(n * 8).map_err(|_| "an offset out of range".into())
    }

    fn state_values(&self, fs: Fs) -> Vec<V> {
        let st = &self.g.states[fs as usize];
        let mut out = Vec::new();
        let mut add = |s: &Slot| {
            if let Slot::Value(v) = s {
                out.push(*v);
            }
        };
        for fr in &st.frames {
            fr.regs.iter().for_each(&mut add);
            if let Some((a, b)) = &fr.construct {
                add(a);
                add(b);
            }
        }
        for o in &st.objects {
            add(&Slot::Value(o.proto));
            o.fields.iter().for_each(&mut add);
        }
        for (c, _, s) in &st.writes {
            add(&Slot::Value(*c));
            add(s);
        }
        out
    }

    // ---- nodes ----

    pub(super) fn js_node(&mut self, v: V) -> Lowering<()> {
        let host = self.host()?;
        let g = self.g;
        match g.op(v) {
            Op::Callee => return if host.native() { Ok(()) } else { Err("the callee outside a native entry".into()) },
            Op::Param(i) => {
                if !host.native() {
                    // The window holds the frame's registers; the header starts with new.target and the constructed `this`.
                    let i = *i as usize;
                    let (base, at) = if i < g.entry_regs { (self.args[1], i) } else { (self.args[2], i - g.entry_regs) };
                    let w = self.load_at(base, Self::words(at)?, Ty::I64);
                    self.define_word(v, w);
                } else if let Some(&w) = host.argument(g.op(v)).and_then(|i| self.args.get(i)) {
                    self.define_passed(v, w);
                }
            }
            Op::I32(x) if g.rep(v) == Rep::Bool => {
                let c = self.unit.int(1, i64::from(*x != 0));
                self.define(v, c);
            }
            Op::I32(x) => {
                let k = self.int(Rep::I32, u64::from(x.cast_unsigned()));
                self.define(v, k);
            }
            Op::F64(x) => {
                let k = self.constant(Rep::F64, x.to_bits())?;
                self.define(v, k);
            }
            Op::Word(w) => {
                let w = self.int(Rep::I64, *w);
                self.define_word(v, w);
            }
            Op::CtxField(off) => {
                let w = self.shared(*off);
                self.define_word(v, w);
            }
            Op::Int(op, x, y, fs) => self.int_op(v, *op, *x, *y, *fs)?,
            Op::Float(op, x, y) => {
                let (a, b) = (self.f64(*x)?, self.f64(*y)?);
                let op = match op {
                    FloatOp::Add => Binary::FAdd,
                    FloatOp::Sub => Binary::FSub,
                    FloatOp::Mul => Binary::FMul,
                    FloatOp::Div => Binary::FDiv,
                };
                let r = self.unit.binary(op, a, b);
                self.define(v, r);
            }
            Op::IntToFloat(x) => {
                let a = self.i32(*x)?;
                let f = self.unit.convert(Convert::SignedToFloat, a, Ty::F64);
                self.define(v, f);
            }
            Op::BoxInt(x) => {
                let a = self.i32(*x)?;
                let f = self.unit.convert(Convert::SignedToFloat, a, Ty::F64);
                let w = self.bits(f);
                self.define(v, w);
            }
            Op::BoxFloat(x) => {
                let f = self.f64(*x)?;
                let bits = self.bits(f);
                let nan = self.unit.fcmp(FCmpPredicate::Uno, f, f);
                let canonical = self.int(Rep::I64, ValueBits::CANONICAL_NAN);
                let w = self.unit.select(nan, canonical, bits);
                self.define(v, w);
            }
            Op::BoxBool(x) => {
                let c = self.flag(*x)?;
                let w = self.unit.convert(Convert::ZExt, c, Ty::I64);
                let w = self.plus(w, ValueBits::FALSE);
                self.define(v, w);
            }
            Op::BoxPtr(x, tag) => {
                let context = self.g.rep(*x) == Rep::Ctx;
                let x = self.word(*x)?;
                let tag = self.int(Rep::I64, *tag);
                let mut w = self.unit.binary(Binary::Or, x, tag);
                if context {
                    // A script has none, which is undefined for the interpreter; the collector would follow a tagged null
                    let none = self.icmp64(ICmpPredicate::Eq, x, 0);
                    let undefined = self.int(Rep::I64, ValueBits::UNDEFINED);
                    w = self.unit.select(none, undefined, w);
                }
                self.define(v, w);
            }
            Op::Untag(x) => {
                let x = self.word(*x)?;
                let p = self.untag(x);
                self.define(v, p);
            }
            Op::UnboxInt(x, fs) => {
                let Some(&w) = self.passed.get(x) else {
                    let x = self.word(*x)?;
                    let i = self.unbox_int(x, *fs);
                    self.define(v, i);
                    return Ok(());
                };
                let int = self.is_int(w);
                let i = self.unit.convert(Convert::Trunc, w, Ty::I32);
                let (float, done) = (self.unit.block(), self.unit.block());
                self.unit.cond_br(int, (done, alloc::vec![i]), (float, Vec::new()));
                self.aside(|me| {
                    me.unit.start(float);
                    let i = me.unbox_int(w, *fs);
                    me.unit.br(done, alloc::vec![i]);
                    Ok(())
                })?;
                let i = self.unit.argument(done, Ty::I32);
                self.unit.start(done);
                self.define(v, i);
            }
            Op::FloatToInt(x, fs) => {
                let f = self.f64(*x)?;
                let raw = self.bits(f);
                let i = self.integral(f, raw, *fs);
                self.define(v, i);
            }
            Op::UnboxFloat(x, fs) => {
                let x = self.word(*x)?;
                self.number(x, *fs);
                let f = self.unit.convert(Convert::Bits, x, Ty::F64);
                self.define(v, f);
            }
            Op::CheckObject(x, fs) => self.tagged(v, *x, OBJECT_TAG, *fs)?,
            Op::CheckString(x, fs) => self.tagged(v, *x, STRING_TAG, *fs)?,
            Op::CheckNotHole(x, fs) => {
                let w = self.word(*x)?;
                let hole = self.icmp64(ICmpPredicate::Eq, w, ValueBits::UNINIT);
                self.exit_if(hole, *fs, Reason::Hole);
                self.define_word(v, w);
            }
            Op::CheckNotLazy(x, fs) => {
                let w = self.word(*x)?;
                let tag = self.tag(w);
                let lazy = self.icmp64(ICmpPredicate::Eq, tag, Value::LAZY_TAG);
                self.exit_if(lazy, *fs, Reason::Shape);
                self.define_word(v, w);
            }
            Op::CheckFunc(p, f, fs) => {
                let c = self.callable(*p, Layout::FAST_CLOSURE_TAG.into(), *fs, Reason::Func)?;
                let id = self.load(c, Layout::FAST_CLOSURE + Layout::CLOSURE_FUNC, Ty::I32)?;
                let other = self.icmp32(ICmpPredicate::Ne, id, f.0.cast_signed());
                self.exit_if(other, *fs, Reason::Func);
            }
            Op::CheckNative(p, native, fs) => {
                let c = self.callable(*p, Layout::FAST_NATIVE_TAG.into(), *fs, Reason::Shape)?;
                let f = self.load(c, Layout::FAST_NATIVE_FN, Ty::I64)?;
                let other = self.icmp64(ICmpPredicate::Ne, f, *native);
                self.exit_if(other, *fs, Reason::Shape);
            }
            Op::CheckShape(p, shape, fs) => {
                let p = self.word(*p)?;
                let s = self.load(p, Layout::OBJECT_SHAPE, Ty::I64)?;
                let other = self.icmp64(ICmpPredicate::Ne, s, shape.as_ref().map_or(0, |s| s.id() as u64));
                self.exit_if(other, *fs, Reason::Shape);
                let class = self.byte(p, Layout::OBJECT_CLASS)?;
                let bit = self.int(Rep::I32, Layout::OBJECT_PLAIN_BIT.into());
                let plain = self.unit.binary(Binary::And, class, bit);
                let exotic = self.icmp32(ICmpPredicate::Eq, plain, 0);
                self.exit_if(exotic, *fs, Reason::Shape);
                if shape.is_none() {
                    let flags = self.byte(p, Layout::OBJECT_FLAGS)?;
                    let bit = self.int(Rep::I32, Layout::OBJECT_DICT_BIT.into());
                    let dict = self.unit.binary(Binary::And, flags, bit);
                    let has = self.icmp32(ICmpPredicate::Ne, dict, 0);
                    self.exit_if(has, *fs, Reason::Shape);
                }
            }
            Op::Check(c, expect, fs) => {
                let mut fail = self.flag(*c)?;
                if *expect {
                    let set = self.unit.int(1, 1);
                    fail = self.unit.binary(Binary::Xor, fail, set);
                }
                self.exit_if(fail, *fs, Reason::Shape);
            }
            Op::CmpInt(c, x, y) if matches!(g.rep(*x), Rep::I32 | Rep::Bool) => {
                let (a, b) = (self.i32(*x)?, self.i32(*y)?);
                let c = self.unit.icmp(Self::signed(*c), a, b);
                self.define_flag(v, c);
            }
            Op::CmpInt(c, x, y) | Op::CmpWord(c, x, y) => {
                let (a, b) = (self.word(*x)?, self.word(*y)?);
                let c = self.unit.icmp(Self::signed(*c), a, b);
                self.define_flag(v, c);
            }
            Op::CmpFloat(c, x, y) => {
                let (a, b) = (self.f64(*x)?, self.f64(*y)?);
                let p = match c {
                    Cond::Lt => FCmpPredicate::Olt,
                    Cond::Le => FCmpPredicate::Ole,
                    Cond::Gt => FCmpPredicate::Ogt,
                    Cond::Ge => FCmpPredicate::Oge,
                    Cond::Eq => FCmpPredicate::Oeq,
                    Cond::Ne => FCmpPredicate::One,
                };
                let c = self.unit.fcmp(p, a, b);
                self.define_flag(v, c);
            }
            Op::LoadWord(base, off) | Op::LoadRaw(base, off) => {
                let base = self.word(*base)?;
                let w = self.load_at(base, *off, Ty::I64);
                self.define_word(v, w);
            }
            Op::LoadPtr(base, off) => {
                let base = self.word(*base)?;
                let w = self.load_at(base, *off, Ty::I64);
                let p = self.untag(w);
                self.define(v, p);
            }
            Op::Load32(base, off) => {
                let base = self.word(*base)?;
                let x = self.load_at(base, *off, Ty::I32);
                let w = self.unit.convert(Convert::SExt, x, Ty::I64);
                self.define_word(v, w);
            }
            Op::StoreCell(base, off, w) => self.store_cell(*base, *off, *w, host)?,
            Op::StoreCellAddr(o, slot) => {
                let o = self.word(*o)?;
                let s = self.load(o, Layout::OBJECT_STORE, Ty::I64)?;
                let s = self.untag(s);
                let at = self.plus(s, (Layout::STORE_CELLS + (*slot as usize).saturating_sub(Layout::INLINE_PROPS) * Layout::CELL) as u64);
                self.define(v, at);
            }
            Op::ContextCell(c, i) => {
                let c = self.word(*c)?;
                let k = *i as usize * Layout::CELL;
                let boxed = self.load(c, Layout::ENV_BOXED_PTR, Ty::I64)?;
                let boxed = self.plus(boxed, k as u64);
                let inline = self.plus(c, (Layout::ENV_INLINE_CELLS + k) as u64);
                let tag = self.byte(c, Layout::ENV_TAG)?;
                let out = self.icmp32(ICmpPredicate::Ne, tag, Layout::ENV_INLINE_TAG.into());
                let cell = self.unit.select(out, boxed, inline);
                self.define(v, cell);
            }
            Op::Poll(fs) => self.poll(*fs, host)?,
            // The runtime takes the epoch over whenever it is called, and gives out later ones.
            Op::GlobalStored => {
                let epoch = self.shared(Shared::EPOCH);
                let next = self.plus(epoch, 1);
                self.set_shared(Shared::EPOCH, next);
            }
            Op::Enter(fs) => self.enter(*fs, host)?,
            Op::Global(k, _, fs) => self.global(v, *k, *fs, host)?,
            Op::Call(h, args, fs) => self.helper(v, *h, args, *fs, host)?,
            Op::CallJit(k, callee, this, args, fs) => {
                if args.len() > Host::ARGS {
                    return Err("a call with too many arguments".into());
                }
                let mut words = alloc::vec![self.context()];
                for x in [callee, this].into_iter().chain(args) {
                    words.push(self.pass(*x)?);
                }
                while words.len() < 3 + Host::ARGS {
                    words.push(self.int(Rep::I64, ValueBits::UNDEFINED));
                }
                let target = *host.targets.get(*k as usize).ok_or("a call to no target")?;
                let w = self.call(target, &words);
                self.define_passed(v, w);
                self.pending(*fs);
            }
            Op::Return(w, pc) => {
                let r = if host.native() {
                    self.pass(*w)?
                } else {
                    let w = self.word(*w)?;
                    self.set_shared(Shared::RET, w);
                    let pc = self.int(Rep::I64, u64::from(*pc));
                    self.set_shared(Shared::RET_PC, pc);
                    self.int(Rep::I64, RETURNED.cast_unsigned())
                };
                self.unit.ret(r);
            }
            Op::Deopt(fs) => {
                let exit = self.exit(*fs, Reason::Always);
                self.unit.br(exit, Vec::new());
            }
            Op::Leave(fs) => {
                let exit = self.exit(*fs, Reason::Left);
                self.unit.br(exit, Vec::new());
            }
            _ => return Err(format!("v{v} has no lowering")),
        }
        Ok(())
    }

    /// The byte at `base + off`, as an `i32`.
    fn byte(&mut self, base: ValueId, off: usize) -> Lowering<ValueId> {
        let b = self.load(base, off, Ty::I8)?;
        Ok(self.unit.convert(Convert::ZExt, b, Ty::I32))
    }

    fn tag(&mut self, w: ValueId) -> ValueId {
        let s = self.int(Rep::I64, u64::from(ValueBits::TAG_SHIFT));
        self.unit.binary(Binary::ShrU, w, s)
    }

    /// Exits when the word `x` is no number.
    fn number(&mut self, x: ValueId, fs: Fs) {
        let other = self.icmp64(ICmpPredicate::Uge, x, ValueBits::BOXED_MIN);
        self.exit_if(other, fs, Reason::Number);
    }

    /// The address in the word `x`, which has the tag `want`.
    fn tagged(&mut self, v: V, x: V, want: u64, fs: Fs) -> Lowering<()> {
        let x = self.word(x)?;
        let tag = self.tag(x);
        let other = self.icmp64(ICmpPredicate::Ne, tag, want >> ValueBits::TAG_SHIFT);
        self.exit_if(other, fs, Reason::Shape);
        let p = self.untag(x);
        self.define_word(v, p);
        Ok(())
    }

    /// What object `p` calls, which has the tag `want`.
    fn callable(&mut self, p: V, want: i32, fs: Fs, reason: Reason) -> Lowering<ValueId> {
        let p = self.word(p)?;
        let c = self.load(p, Layout::OBJECT_CALL, Ty::I64)?;
        let c = self.untag(c);
        let none = self.icmp64(ICmpPredicate::Eq, c, 0);
        self.exit_if(none, fs, reason);
        let tag = self.byte(c, 0)?;
        let other = self.icmp32(ICmpPredicate::Ne, tag, want);
        self.exit_if(other, fs, reason);
        Ok(c)
    }

    /// The float `f` (its bits in `raw`) as an `i32`; exits when it is none, -0 included.
    fn integral(&mut self, f: ValueId, raw: ValueId, fs: Fs) -> ValueId {
        let i = self.unit.convert(Convert::FloatToSigned, f, Ty::I32);
        let back = self.unit.convert(Convert::SignedToFloat, i, Ty::F64);
        let inexact = self.unit.fcmp(FCmpPredicate::Une, f, back);
        self.exit_if(inexact, fs, Reason::Int);
        let zero = self.icmp32(ICmpPredicate::Eq, i, 0);
        let signed = self.icmp64(ICmpPredicate::Ne, raw, 0);
        let minus = self.unit.binary(Binary::And, zero, signed);
        self.exit_if(minus, fs, Reason::Int);
        i
    }

    /// The number in the word `x` as an `i32`; exits when there is none.
    fn unbox_int(&mut self, x: ValueId, fs: Fs) -> ValueId {
        self.number(x, fs);
        let f = self.unit.convert(Convert::Bits, x, Ty::F64);
        self.integral(f, x, fs)
    }

    fn signed(c: Cond) -> ICmpPredicate {
        match c {
            Cond::Lt => ICmpPredicate::Slt,
            Cond::Le => ICmpPredicate::Sle,
            Cond::Gt => ICmpPredicate::Sgt,
            Cond::Ge => ICmpPredicate::Sge,
            Cond::Eq => ICmpPredicate::Eq,
            Cond::Ne => ICmpPredicate::Ne,
        }
    }

    fn int_op(&mut self, v: V, op: IntOp, x: V, y: V, fs: Option<Fs>) -> Lowering<()> {
        let (a, b) = (self.i32(x)?, self.i32(y)?);
        let name = match op {
            IntOp::Add => Binary::Add,
            IntOp::Sub => Binary::Sub,
            IntOp::Mul => Binary::Mul,
            IntOp::Mod => Binary::RemS,
            IntOp::And => Binary::And,
            IntOp::Or => Binary::Or,
            IntOp::Xor => Binary::Xor,
            IntOp::Shl => Binary::Shl,
            IntOp::Sar => Binary::ShrS,
            IntOp::Shr => Binary::ShrU,
        };
        match (op, fs) {
            (IntOp::Add | IntOp::Sub | IntOp::Mul, Some(fs)) => {
                let wa = self.unit.convert(Convert::SExt, a, Ty::I64);
                let wb = self.unit.convert(Convert::SExt, b, Ty::I64);
                let wide = self.unit.binary(name, wa, wb);
                let r = self.unit.convert(Convert::Trunc, wide, Ty::I32);
                self.define(v, r);
                let back = self.unit.convert(Convert::SExt, r, Ty::I64);
                let over = self.unit.icmp(ICmpPredicate::Ne, back, wide);
                self.exit_if(over, fs, Reason::Int);
                if op == IntOp::Mul {
                    let sign = self.unit.binary(Binary::Or, a, b);
                    self.minus_zero(r, sign, fs);
                }
            }
            (IntOp::Mod, None) => return Err("a modulus without a frame state".into()),
            (IntOp::Mod, Some(fs)) => {
                for k in [0, -1] {
                    let bad = self.icmp32(ICmpPredicate::Eq, b, k);
                    self.exit_if(bad, fs, Reason::Int);
                }
                let r = self.unit.binary(name, a, b);
                self.define(v, r);
                self.minus_zero(r, a, fs);
            }
            (IntOp::Shl | IntOp::Sar | IntOp::Shr, _) => {
                let mask = self.int(Rep::I32, 31);
                let n = self.unit.binary(Binary::And, b, mask);
                let r = self.unit.binary(name, a, n);
                self.define(v, r);
                if let (IntOp::Shr, Some(fs)) = (op, fs) {
                    let large = self.icmp32(ICmpPredicate::Slt, r, 0);
                    self.exit_if(large, fs, Reason::Int);
                }
            }
            _ => {
                let r = self.unit.binary(name, a, b);
                self.define(v, r);
            }
        }
        Ok(())
    }

    /// Exits when the result `r` is 0 and `sign` negative: JavaScript's is -0.
    fn minus_zero(&mut self, r: ValueId, sign: ValueId, fs: Fs) {
        let zero = self.icmp32(ICmpPredicate::Eq, r, 0);
        let negative = self.icmp32(ICmpPredicate::Slt, sign, 0);
        let both = self.unit.binary(Binary::And, zero, negative);
        self.exit_if(both, fs, Reason::Int);
    }

    // ---- the runtime ----

    /// A call of the runtime for `h`, which has `operands`, with the words `args`, at most `HELPER_ARGS`: it looks at no more than it has.
    fn helper_call(&mut self, h: Helper, operands: usize, args: &[ValueId], host: &Host<'_>) -> ValueId {
        let id = host.first + self.gen_.calls.len() as u64;
        self.gen_.calls.push(h);
        self.gen_.arity.push(operands);
        let id = self.int(Rep::I64, id);
        let words: Vec<ValueId> = [self.context(), id].into_iter().chain(args.iter().copied()).collect();
        self.call(if matches!(h, Helper::Alloc(_)) { host.alloc } else { host.helper }, &words)
    }

    /// `x % y` of floats: an integer remainder when `x` is an integer from +0 and `y` one from 1, both below 2^63, else the
    /// runtime's. A remainder below zero may be -0, which no integer is.
    fn remainder(&mut self, v: V, x: V, y: V, host: &Host<'_>) -> Lowering<()> {
        const END: u64 = i64::MAX as u64;
        let raw = self.word(x)?;
        // Out of range the conversion gives an end of the integers, or (x86-64) the least one: neither is let through
        let (a, exact) = self.whole(x, raw)?;
        let small = self.icmp64(ICmpPredicate::Ult, a, END);
        let mut fits = self.unit.binary(Binary::And, exact, small);
        let by = self.word(y)?;
        let b = match *self.g.op(y) {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "an integer in range")]
            Op::F64(k) if (1.0..9_007_199_254_740_992.0).contains(&k) && k.fract() == 0.0 => self.int(Rep::I64, k as u64),
            _ => {
                let (b, exact) = self.whole(y, by)?;
                let less = self.plus(b, u64::MAX);
                let small = self.icmp64(ICmpPredicate::Ult, less, END - 1);
                let good = self.unit.binary(Binary::And, exact, small);
                fits = self.unit.binary(Binary::And, fits, good);
                b
            }
        };
        let (fast, slow, done) = (self.unit.block(), self.unit.block(), self.unit.block());
        self.split(fits, fast, slow);
        self.aside(|me| {
            me.unit.start(slow);
            let w = me.helper_call(Helper::ModF, 2, &[raw, by], host);
            let r = me.unit.convert(Convert::Bits, w, Ty::F64);
            me.unit.br(done, alloc::vec![r]);
            Ok(())
        })?;
        self.unit.start(fast);
        let rem = self.unit.binary(Binary::RemS, a, b);
        let r = self.unit.convert(Convert::SignedToFloat, rem, Ty::F64);
        self.unit.br(done, alloc::vec![r]);
        let r = self.unit.argument(done, Ty::F64);
        self.unit.start(done);
        self.define(v, r);
        Ok(())
    }

    /// The float `x`, its bits in `raw`, as an `i64`, and whether it is that integer; -0 is none.
    fn whole(&mut self, x: V, raw: ValueId) -> Lowering<(ValueId, ValueId)> {
        let f = self.f64(x)?;
        let i = self.unit.convert(Convert::FloatToSigned, f, Ty::I64);
        let back = self.unit.convert(Convert::SignedToFloat, i, Ty::F64);
        let back = self.bits(back);
        Ok((i, self.unit.icmp(ICmpPredicate::Eq, back, raw)))
    }

    fn helper(&mut self, v: V, h: Helper, args: &[V], fs: Option<Fs>, host: &Host<'_>) -> Lowering<()> {
        if let (Helper::ModF, &[x, y]) = (h, args) {
            return self.remainder(v, x, y, host);
        }
        if let (Helper::GetKeyed(.., Element::Unknown | Element::Seen), &[o, k], Some(fs)) = (h, args, fs) {
            return self.get_keyed(v, h, o, k, fs, host);
        }
        if let (Helper::SetKeyed(.., Element::Unknown | Element::Seen), &[o, k, x], Some(fs)) = (h, args, fs) {
            return self.set_keyed(h, [o, k, x], fs, host);
        }
        let mut words = args.iter().map(|&x| self.word(x)).collect::<Lowering<Vec<_>>>()?;
        if words.len() > Host::HELPER_ARGS {
            if words.len() > ARGS_WORDS {
                return Err("a helper call with too many operands".into());
            }
            for (i, w) in words.iter().enumerate() {
                self.set_shared(Shared::ARGS + Self::words(i)?, *w);
            }
            words = alloc::vec![self.int(Rep::I64, args.len() as u64)];
        }
        let w = self.helper_call(h, args.len(), &words, host);
        self.define_word(v, w);
        if let Some(fs) = fs
            && h.throws()
        {
            self.pending(fs);
        }
        Ok(())
    }

    /// `o[k]`: an element of an array that is there is loaded, the runtime does the rest.
    fn get_keyed(&mut self, v: V, h: Helper, o: V, k: V, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let (slow, done) = (self.unit.block(), self.unit.block());
        let cell = self.element(o, k, slow)?;
        let w = self.load_at(cell, 0, Ty::I64);
        self.unit.br(done, alloc::vec![w]);
        self.aside(|me| {
            me.unit.start(slow);
            let words = [me.word(o)?, me.word(k)?];
            let w = me.helper_call(h, 2, &words, host);
            me.pending(fs);
            me.unit.br(done, alloc::vec![w]);
            Ok(())
        })?;
        let w = self.unit.argument(done, Ty::I64);
        self.unit.start(done);
        self.define_word(v, w);
        Ok(())
    }

    /// `o[k] = x`: an element of an array that is there is replaced, the runtime does the rest.
    fn set_keyed(&mut self, h: Helper, [o, k, x]: [V; 3], fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let (slow, done) = (self.unit.block(), self.unit.block());
        let cell = self.element(o, k, slow)?;
        let w = self.word(x)?;
        self.store_word(cell, w, host)?;
        self.unit.br(done, Vec::new());
        self.aside(|me| {
            me.unit.start(slow);
            let words = [me.word(o)?, me.word(k)?, me.word(x)?];
            me.helper_call(h, 3, &words, host);
            me.pending(fs);
            me.unit.br(done, Vec::new());
            Ok(())
        })?;
        self.unit.start(done);
        Ok(())
    }

    /// Goes on in a new block when `c`, which is rare, is not set; else to `rare`.
    fn or_else(&mut self, c: ValueId, rare: BlockId) {
        let on = self.unit.block();
        self.unless(c, rare, on);
        self.unit.start(on);
    }

    /// The address of the cell of element `k` of `o`; goes to `slow` when `o` is no array, has no such element or so many that they are in more than two levels.
    fn element(&mut self, o: V, k: V, slow: BlockId) -> Lowering<ValueId> {
        const FAN: u64 = Layout::STORE_FAN as u64;
        let w = self.word(o)?;
        let tag = self.tag(w);
        let other = self.icmp64(ICmpPredicate::Ne, tag, OBJECT_TAG >> ValueBits::TAG_SHIFT);
        self.or_else(other, slow);
        let at = self.untag(w);
        let class = self.byte(at, Layout::OBJECT_CLASS)?;
        let bit = self.int(Rep::I32, u64::from(Layout::OBJECT_ARRAY_BIT));
        let array = self.unit.binary(Binary::And, class, bit);
        let other = self.icmp32(ICmpPredicate::Eq, array, 0);
        self.or_else(other, slow);
        let i = if matches!(self.g.rep(k), Rep::I32) {
            // A negative one is past every length
            let i = self.i32(k)?;
            self.unit.convert(Convert::ZExt, i, Ty::I64)
        } else {
            let raw = self.word(k)?;
            let other = self.icmp64(ICmpPredicate::Uge, raw, ValueBits::BOXED_MIN);
            self.or_else(other, slow);
            let (i, whole) = self.whole(k, raw)?;
            let other = self.unit.inverse(whole).ok_or("a comparison without an inverse")?;
            self.or_else(other, slow);
            i
        };
        let len = self.load(at, Layout::ARRAY_LEN, Ty::I32)?;
        let len = self.unit.convert(Convert::ZExt, len, Ty::I64);
        let past = self.unit.icmp(ICmpPredicate::Uge, i, len);
        self.or_else(past, slow);
        let root = self.load(at, Layout::ARRAY_ROOT, Ty::I64)?;
        let root = self.untag(root);
        let head = self.load(root, 0, Ty::I64)?;
        let (node, leaf) = (self.unit.block(), self.unit.block());
        let many = self.icmp64(ICmpPredicate::Uge, head, Layout::STORE_NODE as u64);
        self.unit.cond_br(many, (node, Vec::new()), (leaf, alloc::vec![root]));
        self.unit.start(node);
        let deeper = self.icmp64(ICmpPredicate::Ne, head, Layout::STORE_NODE as u64 + 1);
        self.or_else(deeper, slow);
        let bits = self.int(Rep::I64, u64::from(FAN.trailing_zeros()));
        let kid = self.unit.binary(Binary::ShrU, i, bits);
        let kid = self.cell(root, kid);
        let kid = self.load_at(kid, 0, Ty::I64);
        let none = self.icmp64(ICmpPredicate::Ult, kid, j8framework::paragc::WORD_POINTER_MIN);
        self.or_else(none, slow);
        let kid = self.untag(kid);
        self.unit.br(leaf, alloc::vec![kid]);
        let cells = self.unit.argument(leaf, Ty::I64);
        self.unit.start(leaf);
        let mask = self.int(Rep::I64, FAN - 1);
        let i = self.unit.binary(Binary::And, i, mask);
        Ok(self.cell(cells, i))
    }

    /// Where cell `i` of the leaf or node at `base` is.
    fn cell(&mut self, base: ValueId, i: ValueId) -> ValueId {
        let size = self.int(Rep::I64, u64::from(Layout::CELL.trailing_zeros()));
        let off = self.unit.binary(Binary::Shl, i, size);
        let at = self.unit.binary(Binary::Add, base, off);
        self.plus(at, Layout::STORE_CELLS as u64)
    }

    /// Stores a word in a heap cell: in place when neither the old one nor the new is a pointer, else through the
    /// collector's barrier.
    fn store_cell(&mut self, base: V, off: i32, w: V, host: &Host<'_>) -> Lowering<()> {
        let (base, w) = (self.word(base)?, self.word(w)?);
        let cell = self.plus(base, i64::from(off).cast_unsigned());
        self.store_word(cell, w, host)
    }

    fn store_word(&mut self, cell: ValueId, w: ValueId, host: &Host<'_>) -> Lowering<()> {
        let p = self.pointer(cell, 0);
        let old = self.unit.load(p, Ty::I64, false);
        let any = self.unit.binary(Binary::Or, old, w);
        let barrier = self.icmp64(ICmpPredicate::Uge, any, j8framework::paragc::WORD_POINTER_MIN);
        let (slow, fast, done) = (self.unit.block(), self.unit.block(), self.unit.block());
        self.unless(barrier, slow, fast);
        self.aside(|me| {
            me.unit.start(slow);
            let ctx = me.context();
            me.call(host.store, &[ctx, cell, w]);
            me.unit.br(done, Vec::new());
            Ok(())
        })?;
        self.unit.start(fast);
        self.unit.store(w, p);
        self.unit.br(done, Vec::new());
        self.unit.start(done);
        Ok(())
    }

    /// Asks the runtime for an interrupt, a collection or a pause when the budget is spent.
    fn poll(&mut self, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let left = self.shared(Shared::BUDGET);
        let spent = self.icmp64(ICmpPredicate::Sle, left, 0);
        self.slow(spent, fs, Reason::Poll, |me| Ok(me.call(host.poll, &[me.context()])))
    }

    /// The frame against the end of the stack. The outermost frame always takes the slow way, where the runtime notes
    /// it (`Host::enter`).
    fn enter(&mut self, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        if !host.native() {
            return Err("a stack check outside a native entry".into());
        }
        let floor = self.shared(Shared::STACK_FLOOR);
        let frame = self.stack()?;
        let deep = self.unit.icmp(ICmpPredicate::Ult, frame, floor);
        self.slow(deep, fs, Reason::Depth, |me| Ok(me.call(host.enter, &[me.context(), frame])))
    }

    /// When `c` is set, asks the runtime, and exits unless it answers 0.
    fn slow(&mut self, c: ValueId, fs: Fs, reason: Reason, ask: impl FnOnce(&mut Self) -> Lowering<ValueId>) -> Lowering<()> {
        let (slow, done) = (self.unit.block(), self.unit.block());
        self.unless(c, slow, done);
        self.aside(|me| {
            me.unit.start(slow);
            let r = ask(me)?;
            let stop = me.icmp64(ICmpPredicate::Ne, r, 0);
            me.exit_if(stop, fs, reason);
            me.unit.br(done, Vec::new());
            Ok(())
        })?;
        self.unit.start(done);
        Ok(())
    }

    /// A global through its cache: a value and the epoch it was read in.
    fn global(&mut self, v: V, k: u32, fs: Fs, host: &Host<'_>) -> Lowering<()> {
        let cache = *host.globals.get(k as usize).ok_or("a global without a cache")?;
        let cache = self.int(Rep::I64, cache);
        let epoch = self.shared(Shared::EPOCH);
        let seen = self.load(cache, 0, Ty::I64)?;
        let hit = self.unit.icmp(ICmpPredicate::Eq, epoch, seen);
        let (fast, slow, done) = (self.unit.block(), self.unit.block(), self.unit.block());
        self.split(hit, fast, slow);
        self.aside(|me| {
            me.unit.start(slow);
            let w = me.helper_call(Helper::GlobalProbe(k), 1, &[cache], host);
            let miss = me.shared(Shared::MISS);
            let missed = me.icmp64(ICmpPredicate::Ne, miss, 0);
            me.exit_if(missed, fs, Reason::Func);
            me.pending(fs);
            me.unit.br(done, alloc::vec![w]);
            Ok(())
        })?;
        self.unit.start(fast);
        let w = self.load(cache, 8, Ty::I64)?;
        self.unit.br(done, alloc::vec![w]);
        let w = self.unit.argument(done, Ty::I64);
        self.unit.start(done);
        self.define_word(v, w);
        Ok(())
    }

    /// The branch on `c` from block `b`.
    pub(super) fn branch(&mut self, b: B, c: V, yes: B, no: B) -> Lowering<()> {
        let c = self.flag(c)?;
        let (yes, no) = (self.edge(b, yes)?, self.edge(b, no)?);
        self.unit.cond_br(c, yes, no);
        Ok(())
    }
}
