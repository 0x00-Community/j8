# JIT: the speculative optimizing tier

`crates/j8jit` is j8's JIT (x86-64 Unix and Windows, AArch64 Linux). It implements the executor's `Tier`: hot functions and hot loops are built
into a **speculative SSA graph** from the inline caches' feedback, optimized, and emitted as x86-64 or AArch64 machine code that
runs directly on the interpreter's frames; when a speculation fails, it **deoptimizes** back to the interpreter.

```text
hot function / loop ─ js_source (bytecode + inline caches ⇒ speculative graph) ─ jellygas: optimize, expand, mliruno ─▶ machine code, on the interpreter's frame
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
| `Native(n)` | compiled code calls compiled code | straight to the callee's code, **no interpreter frame** |

Plain functions (not class constructors, not called with `new`, at most 14 formals) get a native entry: the first three
arguments in registers and the others in words of the context, an int32 argument or result in a word with a tag of its own. Compiled code calls through a cell of the callee's
that has the address of its machine code, or that of the interpreter while there is none.

Script and eval top-level code runs once: it isn't compiled on entry, only its hot loops are (OSR).

## Whose work is what

[jellygas](https://github.com/Jabberwocky238/jellygas) is the engine: the graph and its builder, frame states, the
optimizer, machine code through mliruno, and the exits. `j8jit` tells it what the languages mean:

| File | What it says |
|---|---|
| `js_flow.rs` | where an instruction goes, and which registers it reads and writes |
| `js_source.rs` | what a JavaScript instruction becomes, by what the inline caches have seen (`Source`) |
| `js_nodes.rs` | the nodes only JavaScript has (`Language`), and what they are in the engine's operations (`Expansion`) |
| `wasm_source.rs` | what a WebAssembly instruction becomes |
| `js.rs`, `runtime.rs` | when something is compiled, what is learnt, what machine code calls, and the way back |

## build: bytecode ⇒ speculative graph

The builder is an **abstract interpretation** of the bytecode: for every interpreter register it keeps the value it
holds; `js_source.rs` speculates on what the inline caches saw.

- **Numbers start as int32**, guarded; a failed guard records a hint, and the next compilation uses doubles there;
- **small functions are inlined** (depth at most 3, bodies of at most 80 instructions, recursion at most 2 levels),
  their frames rebuilt on a deopt; other calls go to compiled code or the runtime;
- **objects stay virtual**: fields of objects made here are only tracked by the compiler until something needs the
  object itself (escape analysis);
- **a property is found by shape**: where a load met objects of one shape, a guard is left of finding it; where it met
  two to four, the code tries one after the other (`FoundIn`), and asks the runtime only when it knows that there are
  more (`Found`);
- **what never ran is left out**: in a function the interpreter has run, a property access, a call or a global without a
  trace in its cache is an exit. When code gets there the interpreter goes on, and after some such exits the function is
  compiled anew with what was seen;
- **context slots** read and written here are kept in values and written back only when someone else could look;
- **a loop entered on-stack is peeled once**: what one iteration allocates and the next replaces never exists.

## The nodes of JavaScript

| Kind | Examples |
|---|---|
| boxing | `Box`, `Untag`, `UnboxInt(v, fs)` (guard: an int32, not −0), `UnboxFloat` |
| guards | `CheckObject`, `CheckShape`, `CheckFunc` (the closure runs a given function), `CheckNotHole` |
| questions | `Truthy`, `Same` (`===`), `Equal` (`==`; guard: neither side has to be converted) |
| memory | `ContextCell`, `StoreCell` (with a write barrier when needed), `Global` |
| calls | `Call(helper, …)` (runtime functions), `CallJit` (compiled code) |

Every guard carries a `FrameState`: which instruction, and which register contents, the interpreter resumes with. The
optimizer works on these nodes; only then does `Expansion` turn them into loads, compares and branches.

A guard that fails goes to an exit at the end of the function that stores the frame state's values into the context and
calls `j8_deopt`. No collection runs below machine code, so nothing records which registers hold pointers at a call.

## In the background

`Jit::default()` compiles on other threads (`background.rs`: at most half of the processor's and at most four, from
`functable`'s `MultiThreadExecutor`). The script's thread builds the graph, some tens of microseconds, and goes on interpreting; each
time the function is entered or goes round it asks whether the code is there, and installs it. Each thread has a back end
of its own and makes it anew after 1000 functions, as mliruno keeps every constant and type it has seen.

`Jit::from(n)` compiles while the script waits, so that what is compiled when does not depend on the machine;
`Jit::from(n).in_background()` does not.

## The runtime

`runtime.rs`: what machine code calls and reads.

The context (`shared.rs`) begins with the budget and the number of the exit taken last, then come j8's own fields (the
global object, prototypes, the epoch of the globals, the stack floor …) and the values an exit stores.

- `j8_helper`: slow-path runtime functions (property access, allocation, generic operators);
- `j8_poll`: loops check the budget, termination and interrupt requests; a set request deoptimizes at the check and
  the interpreter handles it, so machine code can be interrupted like the interpreter;
- `j8_deopt`: the deoptimization entry;
- `j8_enter`: a frame below the stack floor asks it whether that is too deep. Before the interpreter enters machine code
  it sets the floor to the maximum, so the outermost function always asks once and its frame is noted: when that one
  deoptimizes its frames go back to the interpreter, while an inner one's are interpreted inside `j8_deopt`;
- a deep recursion that is handed back to the interpreter is still held to the interpreter's limit: it is checked each time
  machine code is entered.

## Deopts and learning

When a guard fails, `j8_deopt` rebuilds the interpreter frames from the frame state (inlined callees included) and the
interpreter goes on. The JIT leaves a hint by reason:

| Reason | Hint |
|---|---|
| int32 speculation failed | doubles there next time (`HINT_FLOAT`) |
| type / shape mismatch | the generic path there next time (`HINT_GENERIC`); for a load of a property first all shapes its cache knows (`HINT_SHAPES`) |
| reached what had not run | it is compiled next time (`HINT_SEEN`); this does not count as one of the 24 below |
| the callee was not the one speculated | no inlining + generic (`HINT_NO_INLINE`) |
| bytecode the JIT doesn't compile | that inlined call isn't inlined next time; a function's own code is given up |

The code that failed is dropped and recompiled with the hints when it is hot again. After 24 deopts of one function,
the JIT gives up on it, and it is interpreted from then on.

## WebAssembly

WebAssembly goes through the same builder, optimizer and back end; only the translation of single instructions is
separate (`wasm_source.rs`). Its types are known, so nothing is speculated or deoptimized. Functions that use
`br_on_cast` stay interpreted.
