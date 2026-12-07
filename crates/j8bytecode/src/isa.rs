//! The instruction set: one hand-written variant per operation (Discussion #153, topics 3–8).
//!
//! Each `#[op(...)]` gives the opcode (`code`, stable across versions, inside its extension's block), the format,
//! the extension, the tiers, the feedback entry kind, whether the generic and guarded tiers are safepoints, the
//! mnemonic and, when they differ from the format's default, the kinds of the text operands (`args`, see `Arg`).

/// One operation of the instruction set.
#[j8macros::isa]
pub enum Op {
    // ---- Base: moves and constants ----
    /// `mov d, a`: `d = a`.
    #[op(code = 0x001, fmt = R, ext = Base, tiers = [generic], asm = "mov", args = [reg, reg, none])]
    Mov,
    /// `li d, imm32`: an int32 constant (boxed in generic, raw bits in raw).
    #[op(code = 0x002, fmt = U, ext = Base, tiers = [generic, raw], asm = "li")]
    LoadInt,
    /// `lk d, #k`: a constant from the pool.
    #[op(code = 0x003, fmt = U, ext = Base, tiers = [generic], asm = "lk", args = [reg, pool])]
    LoadConst,

    // ---- Base: arithmetic ----
    /// `add d, a, b`
    #[op(code = 0x010, fmt = R, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "add")]
    Add,
    /// `sub d, a, b`
    #[op(code = 0x011, fmt = R, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "sub")]
    Sub,
    /// `mul d, a, b`
    #[op(code = 0x012, fmt = R, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "mul")]
    Mul,
    /// `addi d, a, imm16`
    #[op(code = 0x018, fmt = I, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "addi")]
    AddImm,

    // ---- Base: control flow ----
    /// `j off`
    #[op(code = 0x020, fmt = B, ext = Base, tiers = [generic], asm = "j", args = [none, none, off])]
    Jump,
    /// `jlt a, b, off`: branch when `a < b`.
    #[op(code = 0x021, fmt = B, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "jlt")]
    JumpIfLt,
    /// `jlt.ri a, imm16, off`: branch when `a < imm16`.
    #[op(code = 0x022, fmt = B, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, safepoint, asm = "jlt.ri", args = [reg, imm, off])]
    JumpIfLtImm,
    /// `jeq a, b, off`: branch when `a === b`.
    #[op(code = 0x023, fmt = B, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, asm = "jeq")]
    JumpIfEq,
    /// `jeq.ri a, imm16, off`: branch when `a === imm16`.
    #[op(code = 0x024, fmt = B, ext = Base, tiers = [generic, guarded, raw], feedback = TypeHistory, asm = "jeq.ri", args = [reg, imm, off])]
    JumpIfEqImm,
    /// `loopinc a, limit, off`: `a += 1`; branch back when `a < limit`; interrupt check.
    #[op(code = 0x028, fmt = B, ext = Base, tiers = [generic, guarded, raw], feedback = LoopCounter, safepoint, asm = "loopinc")]
    LoopInc,

    // ---- Base: calls ----
    /// `call d, argc, base`: callee in `base`, receiver in `base + 1`, arguments after it.
    #[op(code = 0x030, fmt = R, ext = Base, tiers = [generic, guarded], feedback = Call, safepoint, asm = "call", args = [reg, count, reg])]
    Call,
    /// `ret a`
    #[op(code = 0x031, fmt = R, ext = Base, tiers = [generic], asm = "ret", args = [none, reg, none])]
    Return,

    // ---- J: JS semantics ----
    /// `call.named #name, argc, base`: callee = `base + 1`.name; result into `base`.
    #[op(code = 0x200, fmt = R, ext = J, tiers = [generic, guarded], feedback = Call, safepoint, asm = "call.named", args = [pool, count, reg])]
    CallNamed,
    /// `call.global #name, argc, base`: callee = global `name`, receiver `undefined`; result into `base`.
    #[op(code = 0x201, fmt = R, ext = J, tiers = [generic, guarded], feedback = Call, safepoint, asm = "call.global", args = [pool, count, reg])]
    CallGlobal,
    /// `get.named d, a, #name`: `d = a.name`.
    #[op(code = 0x210, fmt = I, ext = J, tiers = [generic, guarded], feedback = Property, safepoint, asm = "get.named", args = [reg, reg, pool])]
    GetNamed,
    /// `set.named d, a, #name`: `a.name = d`.
    #[op(code = 0x211, fmt = I, ext = J, tiers = [generic, guarded], feedback = Property, safepoint, asm = "set.named", args = [reg, reg, pool])]
    SetNamed,
    /// `ld.global d, #name`
    #[op(code = 0x218, fmt = U, ext = J, tiers = [generic, guarded], feedback = Global, safepoint, asm = "ld.global", args = [reg, pool])]
    LoadGlobal,
}
