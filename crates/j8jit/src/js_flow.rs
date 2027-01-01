//! What the instructions of a JavaScript function read, write and lead to.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use j8bytecode::{Arg, Constant, Fmt, Insn, Op};
use j8executor::{CallSeen, JitFunction};
use jellygas::Step;

/// What is known of a function before a graph of it is built.
pub struct About {
    /// It is no generator, and every jump leads to an instruction.
    pub ok: bool,
    /// The head of every loop and the instruction that goes back to it.
    pub loops: Vec<(u32, u32)>,
    /// The globals it stores.
    pub stores: BTreeSet<String>,
    /// It constructs what is not one function of a script.
    pub constructs: bool,
    /// By instruction that is only come to after something thrown was caught, the registers that got what was: what was in them before is not read.
    caught: BTreeMap<u32, BTreeSet<usize>>,
}

impl From<JitFunction<'_>> for About {
    fn from(f: JitFunction<'_>) -> Self {
        let mut about = Self { ok: true, loops: Vec::new(), stores: BTreeSet::new(), constructs: false, caught: BTreeMap::new() };
        for (pc, i) in (0..).zip(0..f.len()) {
            let w = f.insn(i);
            match w.op() {
                None | Some(Op::SuspendGenerator | Op::ResumeGenerator | Op::GeneratorSwitch) => about.ok = false,
                Some(Op::StoreGlobal | Op::StoreGlobalSloppy) => _ = about.stores.insert(String::from(f.name(w.imm32() as usize))),
                Some(Op::Construct) => about.constructs |= matches!(f.call(i), CallSeen::Native(_) | CallSeen::Many),
                _ => {}
            }
            let targets = About::targets(f, pc);
            about.ok &= targets.iter().all(|&t| (t as usize) < f.len());
            about.loops.extend(targets.into_iter().filter(|&t| t <= pc).map(|t| (t, pc)));
        }
        if about.ok {
            about.caught = Self::caught(f);
        }
        about
    }
}

impl About {
    /// Where control goes from `pc` when nothing is thrown.
    fn successors(f: JitFunction<'_>, pc: u32) -> Vec<u32> {
        let mut to = Self::targets(f, pc);
        to.extend(f.insn(pc as usize).op().is_some_and(Self::falls).then_some(pc + 1));
        to.retain(|&t| (t as usize) < f.len());
        to
    }

    /// [`About::caught`]: what is so on every way to the instruction.
    fn caught(f: JitFunction<'_>) -> BTreeMap<u32, BTreeSet<usize>> {
        let mut normal = BTreeSet::new();
        let mut open = vec![0];
        while let Some(pc) = open.pop() {
            if normal.insert(pc) {
                open.extend(Self::successors(f, pc));
            }
        }
        let thrown = |pc: u32, had: &BTreeSet<usize>| f.handler(pc).map(|(to, register)| (to, had.iter().copied().chain([register]).collect::<BTreeSet<usize>>()));
        let mut caught: BTreeMap<u32, BTreeSet<usize>> = BTreeMap::new();
        let mut open: Vec<(u32, BTreeSet<usize>)> = normal.iter().filter_map(|&pc| thrown(pc, &BTreeSet::new())).collect();
        while let Some((pc, had)) = open.pop() {
            if normal.contains(&pc) {
                continue;
            }
            let had = match caught.get(&pc) {
                Some(old) if old.is_subset(&had) => continue,
                Some(old) => old & &had,
                None => had,
            };
            open.extend(Self::successors(f, pc).into_iter().map(|to| (to, had.clone())).chain(thrown(pc, &had)));
            caught.insert(pc, had);
        }
        caught
    }

    /// The loops the instruction is in.
    pub fn around(&self, pc: u32) -> impl Iterator<Item = (u32, u32)> {
        self.loops.iter().copied().filter(move |&(head, end)| (head..=end).contains(&pc))
    }

    /// Whether control can go on to the next instruction.
    fn falls(op: Op) -> bool {
        !matches!(op, Op::Jump | Op::JumpLong | Op::JumpLoop | Op::Return | Op::ReturnN | Op::Throw | Op::ReThrow | Op::Unreachable | Op::Abort)
    }

    /// The instruction `off` instructions from `pc`.
    pub fn at(pc: u32, off: i32) -> u32 {
        pc.checked_add_signed(off).unwrap_or(u32::MAX)
    }

    /// Where the instruction goes besides the next one.
    fn targets(f: JitFunction<'_>, pc: u32) -> Vec<u32> {
        let w = f.insn(pc as usize);
        let Some(op) = w.op() else { return Vec::new() };
        match op {
            Op::JumpLong => vec![Self::at(pc, w.imm32().cast_signed())],
            Op::JumpTable | Op::JumpTable32 => match f.constant(usize::from(w.b())) {
                Some(Constant::JumpTable(t)) => t.iter().filter(|&&o| o != u32::MAX).map(|o| Self::at(pc, o.cast_signed())).collect(),
                _ => Vec::new(),
            },
            _ if op.spec().fmt() == Fmt::B && op.spec().args()[2] == Arg::Off => vec![Self::at(pc, i32::from(w.off()))],
            _ => Vec::new(),
        }
    }

    pub fn step(&self, f: JitFunction<'_>, pc: u32) -> Step {
        let registers = f.registers();
        let w = f.insn(pc as usize);
        let (mut reads, mut writes) = Self::uses(w).unwrap_or_else(|| ((0..registers).collect(), Vec::new()));
        // The interpreter looks at the callee and the receiver of a frame too
        reads.extend([0, 1]);
        reads.retain(|&x| x < registers);
        writes.retain(|&x| x < registers);
        if let Some(caught) = self.caught.get(&pc) {
            reads.retain(|r| !caught.contains(r));
        }
        reads.sort_unstable();
        reads.dedup();
        Step { reads, writes, targets: Self::targets(f, pc), seldom: f.handler(pc).map(|h| h.0).into_iter().collect(), next: w.op().is_some_and(Self::falls) }
    }

    /// The registers an instruction reads and writes; `None` when it may read any.
    fn uses(w: Insn) -> Option<(Vec<usize>, Vec<usize>)> {
        let op = w.op()?;
        let (d, a, b) = (usize::from(w.d()), usize::from(w.a()), usize::from(w.b()));
        let range = |from: usize, n: usize| (from..from + n).collect::<Vec<usize>>();
        Some(match op {
            Op::LoadInt
            | Op::LoadConst
            | Op::LoadUndefined
            | Op::LoadNull
            | Op::LoadTrue
            | Op::LoadFalse
            | Op::LoadHole
            | Op::NewObject
            | Op::NewObjectEmpty
            | Op::NewArray
            | Op::NewArrayEmpty
            | Op::GetTemplateObject
            | Op::NewUnmappedArguments
            | Op::NewRestParameter
            | Op::LoadGlobal
            | Op::LoadGlobalTypeof
            | Op::LoadModule
            | Op::LoadNewTarget
            | Op::NewRegExp => (vec![], vec![d]),
            Op::StoreGlobal | Op::StoreGlobalSloppy | Op::StoreModule | Op::CheckHole | Op::CheckSuperCalled | Op::CheckSuperNotCalled | Op::CheckSuperConstructor => (vec![d], vec![]),
            Op::SetNamed | Op::SetNamedSloppy | Op::DefineNamed | Op::StoreContext | Op::StoreLookupStrict | Op::StoreLookupSloppy | Op::StoreLookupHoisting | Op::InitializeLookupThis => {
                (vec![d, a], vec![])
            }
            Op::SetKeyed
            | Op::SetKeyedSloppy
            | Op::SetPrivate
            | Op::DefinePrivate
            | Op::DefineKeyed
            | Op::DefineInLiteral
            | Op::DefineInLiteralNamed
            | Op::SetInArrayLiteral
            | Op::DefineKeyedNamed => (vec![d, a, b], vec![]),
            Op::GetNamedSuper | Op::NewCatchContext | Op::NewWithContext => (vec![d, a], vec![d]),
            Op::LoopInc => (vec![a, b], vec![a]),
            Op::Call | Op::Construct | Op::CallSpread | Op::ConstructSpread => (range(b, 2 + a), vec![d]),
            Op::CallNamed | Op::CallGlobal => (range(b, 2 + a), vec![b]),
            Op::CallRuntime | Op::CallIntrinsic | Op::CallJsRuntime => (range(b, a), vec![]),
            Op::ForInPrepare => (vec![a], range(d, 3)),
            Op::ForInNext => (range(b, 4).into_iter().chain([a]).collect(), vec![d]),
            Op::FindConstructor => (vec![a, b], vec![d, d + 1]),
            Op::ReturnN => (range(a, b), vec![]),
            Op::JumpTable => (vec![a], vec![]),
            Op::ConstructForward | Op::NewMappedArguments | Op::SuspendGenerator | Op::ResumeGenerator | Op::GeneratorSwitch | Op::Debugger => return None,
            _ => {
                let spec = op.spec();
                let [p, q, r] = spec.args();
                let (read, written): (&[(Arg, usize)], bool) = match spec.fmt() {
                    Fmt::B => (&[(p, a), (q, b)], false),
                    Fmt::U => (&[], true),
                    Fmt::R | Fmt::I => (&[(q, a), (r, b)], true),
                };
                let reads = read.iter().filter(|x| x.0 == Arg::Reg).map(|x| x.1).collect();
                (reads, if written && p == Arg::Reg { vec![d] } else { vec![] })
            }
        })
    }
}
