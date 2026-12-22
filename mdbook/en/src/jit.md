# JIT: the speculative optimizing tier

`crates/j8jit` is j8's JIT (x86-64 Unix and Windows, AArch64 Linux). It implements the executor's `Tier`: hot functions and hot loops are built
into a **speculative SSA graph** from the inline caches' feedback, optimized, and emitted as x86-64 or AArch64 machine code that
runs directly on the interpreter's frames; when a speculation fails, it **deoptimizes** back to the interpreter.

```text
hot function / loop ─ build (bytecode + inline caches ⇒ speculative graph) ─ opt ─ lower (llvm.func) ─ mliruno ─▶ machine code, on the interpreter's frame
a guard fails ─▶ j8_deopt rebuilds the interpreter frames; the hint it leaves shapes the next compilation
```

j8's plan is to **skip a baseline compiler and go straight to a speculative optimizing tier** (inlining, escape
analysis, deoptimization, OSR), aiming to match V8 with its JIT on common benchmarks.

## Turning it on

```rust,ignore
use std::rc::Rc;
let executor = j8executor::Executor::default().with_tier(Rc::new(j8jit::Jit::default()));
```

- `dune --jit` and `J8_TEST262_JIT=1` (test262 runs its baseline with the JIT) turn it on;
- `Jit::from(n)` sets the hotness threshold (default `Jit::THRESHOLD` = 8000); 0 compiles every function on its first
  call;
- debugging: `J8_JIT_LOG` (compilations and deopts), `J8_JIT_IR` (prints the graph), `J8_JIT_BIN=<dir>` (writes the
  machine code to files).

## Three entries

| `Kind` | When | How it runs |
|---|---|---|
| `Enter` | the interpreter calls a hot function | on the frame the interpreter built for it |
| `Osr(at)` | loop header `at` has jumped back often enough | on the current frame, entering mid-loop |
| `Native(n)` | compiled code calls compiled code | straight through the callee's trampoline, **no interpreter frame** |

Plain functions (not class constructors, not called with `new`, at most 3 formals) get a native entry: arguments in
registers, int32 results back unboxed through a second return register. Every function has a trampoline
`jmp [rip + cell]` (AArch64: `ldr x16, cell; br x16`): its machine code when it has some, otherwise the interpreter.

Script and eval top-level code runs once: it isn't compiled on entry, only its hot loops are (OSR).

## build: bytecode ⇒ speculative graph

`j8graph` is an **abstract interpretation** of the bytecode: for every interpreter register it keeps the IR value it
holds, speculating on what the inline caches saw.

- **Numbers start as int32**, guarded; a failed guard records a hint, and the next compilation uses doubles there;
- **small functions are inlined** (depth at most 4, bodies of at most 80 instructions, recursion unrolled at most 2
  levels), their frames rebuilt on a deopt; other calls go to compiled code or the runtime;
- **objects stay virtual**: fields of objects made here are only tracked by the compiler until something needs the
  object itself (escape analysis);
- **context slots** read and written here are kept in values and written back only when someone else could look;
- **a loop entered on-stack is peeled once**: what one iteration allocates and the next replaces never exists.

The bytecode is walked region by region (`Region`), each region's blocks in order: forward edges always go to blocks
not walked yet, so a block's state is the merge of its predecessors'; a loop header speculates on its back edges (phis
for everything live), and the walk restarts with a hint when a back edge disagrees (at most 12 times).

`cfg.rs` gives the blocks, loops and liveness over the frame's registers (`r0 … r(R-1)`, the same window the
interpreter uses), from the uses and definitions each instruction's operand kinds declare.

## The IR

`ir.rs`: basic blocks in SSA form, each instruction one value with a representation (`Rep`: int32, double, word …).

```text
Block { phis…, insts…, terminator }      a terminator is Jump / Branch / Return / Deopt
Inst  { op, rep }                        operands are value ids
FrameState { func, pc, slots…, parent }  what each interpreter register holds at a guard (virtual objects too)
```

Typical `Op`s:

| Kind | Examples |
|---|---|
| constants and parameters | `I32`, `F64`, `Word`, `Param`, `Callee`, `Phi` |
| arithmetic | `Int(op, a, b, fs)` (with a frame state when it can overflow), `Float`, `IntToFloat` |
| boxing | `BoxInt`, `BoxFloat`, `UnboxInt(v, fs)` (guard: an int32, not −0), `UnboxFloat` |
| guards | `CheckObject`, `CheckShape`, `CheckFunc` (the closure runs a given function), `CheckNotHole` |
| memory | `LoadWord`, `LoadPtr`, `StoreCell` (with a write barrier when needed), `ContextCell` |
| calls | `Call(helper, …)` (runtime functions), `CallJit` (compiled code) |

Every guard carries a `FrameState`: which instruction, and which register contents, the interpreter resumes with.

## opt and lowering

- `opt.rs`: phis that pick one value go away, so does whatever nothing needs, and checks that don't change in a loop
  move before it;
- `j8codegen/src/lower.rs`: **graph ⇒ `llvm.func`**. Every node is an SSA value, a phi an argument of its block; the
  nodes only JavaScript has (speculation, values, runtime calls) are in `lower/js.rs`;
- `j8codegen/src/native.rs`: [mliruno](https://crates.io/crates/mliruno) compiles the whole function: canonicalization,
  common subexpressions, loop hoisting, then instruction selection, register allocation (x86-64 or AArch64) and
  encoding. A graph it can't compile stays in the interpreter.

Guards that fail go to an exit block at the end of the function that stores the frame state's values into `Shared::buf`
and calls `j8_deopt`. No collection runs below machine code, so nothing records which registers hold pointers at a call.

## In the background

`Jit::default()` compiles on other threads (`background.rs`: at most half of the processor's and at most four, from
`functable`'s `MultiThreadExecutor`). The script's thread builds the graph, some tens of microseconds, and goes on interpreting; each
time the function is entered or goes round it asks whether the code is there, and installs it. Each thread has a back end
of its own and makes it anew after 1000 functions, as mliruno keeps every constant and type it has seen.

`Jit::from(n)` compiles while the script waits, so that what is compiled when does not depend on the machine;
`Jit::from(n).in_background()` does not.

## The runtime

`runtime.rs`: what machine code calls and reads.

```text
Ctx  +0 budget  +8 pending  +16 global  +24 script scope  +32 Object.prototype  +40 ret  +48 ret pc
     +64 depth  +72 depth limit  +80 epoch  +88 miss  +96 stack floor  +120 String.prototype
     +144 ARGS (16 words)  +272 BUF (deopt values)
```

- `j8_helper`: slow-path runtime functions (property access, allocation, generic operators);
- `j8_poll`: loops check the budget, termination and interrupt requests; a set request deoptimizes at the check and
  the interpreter handles it, so machine code can be interrupted like the interpreter;
- `j8_deopt`: the deoptimization entry;
- `j8_enter`: a frame below the stack floor asks it whether that is too deep. Before the interpreter enters machine code
  it sets the floor to the maximum, so the outermost function always asks once and its frame is noted: when that one
  deoptimizes its frames go back to the interpreter, while an inner one's are interpreted inside `j8_deopt`;
- executable memory comes from `mmap` on Unix and `VirtualAlloc` on Windows.

## Deopts and learning

When a guard fails, `j8_deopt` rebuilds the interpreter frames from the frame state (inlined callees included) and the
interpreter goes on. The JIT leaves a hint by reason:

| Reason | Hint |
|---|---|
| int32 speculation failed | doubles there next time (`HINT_FLOAT`) |
| type / shape mismatch | the generic path there next time (`HINT_GENERIC`) |
| the callee was not the one speculated | no inlining + generic (`HINT_NO_INLINE`) |
| bytecode the JIT doesn't compile | that inlined call isn't inlined next time; a function's own code is given up |

The code that failed is dropped and recompiled with the hints when it is hot again. After 24 deopts of one function,
the JIT gives up on it, and it is interpreted from then on.

## WebAssembly

WebAssembly compiles to the same bytecode and goes through **the same graph builder** (`j8graph`'s `Builder`): blocks,
loops, merges and back edges are shared, and only the translation of single instructions is separate (JavaScript's in
`build.rs`, WebAssembly's in `wasm.rs`). Its types are known, so nothing is speculated or deoptimized; the IR carries
the scalar bytecode instructions as they are (`Op::Scalar`). Memory 0's base and length, and the address and value of
number globals, are registers the builder adds behind the function's own.

Its graphs go through the same `lower.rs` and mliruno pipeline as JavaScript's. On x86-64 mliruno doesn't select square
roots, rounding, minimum and maximum yet; functions that use them stay interpreted.
