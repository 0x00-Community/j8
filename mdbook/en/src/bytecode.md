# Bytecode: one instruction set for JS and WebAssembly

`crates/j8bytecode` only defines the code; JS / WebAssembly ⇒ code belongs to the [compiler](compiler.md). It is j8's
**dependency root**: it depends on no other j8 crate (it only uses the `j8macros` procedural macros for its tables).

The instruction set was designed in [Discussion #153](https://github.com/0x00-Community/j8/discussions/153). It
replaced the V8 Ignition bytecode j8 used up to 0.6: Ignition is an accumulator machine with variable-length
instructions, and j8 wanted one fixed-width, three-address form that JS and WebAssembly share and that the interpreter
and the JIT read the same way.

## The instruction word

Every instruction is one 64-bit word (`Insn`); the fields never move:

```text
63          48 47          32 31          16 15    4 3   2 1    0
[     b:16    ][     a:16    ][     d:16    ][op:12 ][fmt ][tier ]
```

The format only says whether a field is a register or part of an immediate:

| Format | Text operands | Fields |
|---|---|---|
| `R` | `d, a, b` | three 16-bit fields |
| `I` | `d, a, imm16` | `b` is a signed immediate |
| `B` | `a, b, off16` | `d` is a signed branch offset, in instructions, from the branch itself |
| `U` | `d, imm32` | `a` (low half) and `b` (high half) form a 32-bit immediate |

Where an operation needs one more input than its format has fields, `d` is that input as well as the result.

## Opcodes and extensions

`Op` lists every operation by hand in `src/isa.rs`, one variant each; `#[j8macros::isa]` turns the `#[op(...)]` on each
variant into its table (`Op::spec()`: format, extension, tiers, feedback kind, whether it is a safepoint, mnemonic,
operand kinds) and `Op::from_wasm()`, the operation a WebAssembly opcode becomes. Opcodes are stable across versions and
each extension owns a block of them (`Ext`):

| Extension | Opcodes | Contents |
|---|---|---|
| `Base` | `0x000–0x1ff` | moves, constants, integer arithmetic, compare-and-branch, calls: shared by JS and WebAssembly |
| `J` | `0x200–0x5ff` | JS semantics: properties, globals, contexts, closures, iterators, generators |
| `F` | `0x600–0x7ff` | floating point |
| `M` | `0x800–0x9ff` | linear memory and tables |
| `G` | `0xa00–0xbff` | WebAssembly GC |
| `V` | `0xc00–0xeff` | SIMD |
| `E` | `0xf00–0xfff` | exceptions |

## Tiers

The two low bits say which semantics an instruction runs with; rewriting a guarded instruction changes only this field.

| Tier | Suffix | Semantics |
|---|---|---|
| generic | none | full JS semantics |
| guarded | `.g` | a speculation with a fallback; a failed guard rewrites the instruction |
| raw | `.r` | the types are proven, no guard; shared with WebAssembly (`add.r` is `i32.add`) |

The JS compiler emits the generic tier, the WebAssembly compiler the raw tier.

## Registers and the frame

A register machine without an accumulator. A function's registers are one window of the value stack:

```text
r0        the callee
r1        the receiver (this)
r2 …      the declared parameters
then      locals and temporaries, up to Code::registers
```

Calls use the Lua window: the callee in `base`, the receiver in `base + 1`, the arguments after them; the callee's frame
starts at the window, and its result goes to the register the instruction names. Contexts live in registers like any
other value: a closure's context is read with `ctx.of`, entering a scope with a context puts the new one in a register,
leaving it just stops using that register.

## Feedback

An instruction has a feedback entry when its opcode declares a kind (`FeedbackKind`): `Property` (shape, slot, holder,
transition), `Global`, `Call`, `TypeHistory` (operand and result types, overflow), `LoopCounter`, `Allocation`. The
entries are not stored in the code: the executor allocates them when it loads a function, and the [JIT](jit.md)
speculates on them.

A safepoint is an instruction that can allocate, call, throw or deoptimize in its generic and guarded tiers (the raw
tier never does). `Code::kinds` lists the safepoints where some register holds an unboxed scalar, so the GC skips it.

## The shape of compiled code

| Type | Contents |
|---|---|
| `Unit` | the functions of one script, module or eval; `Unit::MAIN` is the top level |
| `Function` | name, kind (`FunctionKind`), strictness, `length`, scope info, source range, code |
| `Code` | instructions, constant pool, handler table, source positions, debug table, parameter / register counts, safepoint kinds |
| `Constant` | strings, numbers, BigInts, functions, scope infos, object / array / class boilerplates, template objects, jump tables, WebAssembly constants … |
| `HandlerEntry` | `[start, end)` in instructions, handler, context register, catch prediction |

`Runtime`, `Intrinsic`, `NativeContextIndex`, `FunctionKind`, `ScopeType` and `VariableMode` (`src/v8.rs`) are the V8
notions the compiler and executor still share, listed by hand, only what j8 uses.

## The text form

`Asm::print` and `Asm::parse` round-trip. The tier is a mnemonic suffix; operands are written by kind (`Arg`): `r12`,
`-5`, `#12` (a pool index), `2` (a count), and branch targets as a label or `.+3` / `.-2`.

```js
function add(a, b) { return a + b; }
let s = 0;
for (let i = 0; i < 10; i++) s = add(s, i);
s
```

compiles to (`J8_LIST=<file or source> cargo test -p j8compiler list -- --ignored --nocapture` prints it):

```text
== 0  params=0 registers=10
  #0 Declarations([GlobalDeclaration { name: "add", function: Some(1) }])
  #1 String("add")
  ctx.of     r2, r0          ; the script context
  lk         r4, #0
  mov        r5, r0
  call.rt    23, 2, r4       ; DeclareGlobals: declares the top-level function add
  li         r4, 0
  st.ctx     r4, r2, 2       ; let s = 0 (top-level lets live in the script context)
  li         r4, 0           ; i = 0, in register r4
L7:
  jlt.ri     r4, 10, L9      ; compare with an immediate and branch
  j          L17
L9:
  ld.global  r6, #1          ; the callee …
  undef      r7              ; … an undefined receiver …
  ld.ctx     r8, r2, 2
  mov        r9, r4          ; … and two arguments: the call window r6…r9
  call       r5, 2, r6
  st.ctx     r5, r2, 2
  addi       r4, r4, 1
  jloop      L7              ; the back edge: counted, where OSR enters
L17:
  ld.ctx     r3, r2, 2
  ret        r3
== 1 add params=2 registers=6
  ctx.of     r4, r0
  add        r5, r2, r3      ; a + b: parameters are r2, r3
  ret        r5
```
