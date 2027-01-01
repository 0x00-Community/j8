# j8executor

**English** · [简体中文](README.zh-CN.md)

The compiler and the bytecode executor of [j8](https://github.com/0x00-Community/j8): it turns JavaScript and
WebAssembly into the three-address register bytecode of `j8bytecode`, runs it (`Executor<'p>`: `eval`, resumable `start` / `resume`) and drives the JS event loops
(`EventLoop` / `EventLoopSet`).

`WasmStore` runs WebAssembly: host functions / tables / memories / globals, `instantiate` (import linking, globals,
tables, memories, element and data segments, start function) and `invoke`. The interpreter decodes each function's
bytecode once, keeps 64-bit register slots on one stack (a callee's frame starts at the caller's argument registers, so
arguments and results are never copied), uses an explicit frame stack, and traps with `WasmTrap`.
Every call that can touch the heap takes the isolate's `Mutation` (`Isolate::scope`): structs, arrays and exceptions are
paragc objects (reference fields in `WordSlot`s), and tables, reference globals and element segments are rooted cells, so
collections between calls reclaim and move them. Type indices are canonicalized per store (equal recursive groups share
ids), which casts, `call_indirect` and import matching check subtyping against.
Instances, functions, tables, memories, globals and tags are heap objects too, reclaimed once unreachable.

`WebAssembly<I>` wraps any `Intrinsics` and adds the `WebAssembly` namespace: `validate` / `compile` / `instantiate`,
`Module`, `Instance`, `Memory` (its `buffer` aliases linear memory and is detached on growth), `Table`, `Global`, `Tag`,
`Exception`, `JSTag`, `CompileError` / `LinkError` / `RuntimeError`, the `wasm:js-string` builtins and imported string
constants. JS exceptions cross wasm as `JSTag` exceptions; wasm GC objects reach JS as opaque objects.

## The compiler

JavaScript is parsed with [oxc](https://oxc.rs). Every piece of JS goes through here before it runs — scripts, ES modules, and dynamic code
(`eval`, `Function`); there is no AST interpreter.

WebAssembly goes the same way: `CompileWasm::compile_wasm` validates a binary module with
[wasmparser](https://crates.io/crates/wasmparser) (WebAssembly 3.0 features) and turns every function body into
j8's WebAssembly register bytecode (`j8bytecode::WasmModule`). Each operand-stack slot is a fixed register above the
locals, so block results already sit where they are expected; only branches move values. `local.get` pushes a
reference to the local rather than a copy (materialized only before control flow, calls or a write to that local), and
`local.set` right after an instruction retargets that instruction's destination to the local. Constant expressions
(global / table initializers, segment offsets and elements) are compiled into small functions too. Types keep their
recursive groups and declared supertypes; `try_table` becomes a handler table plus one landing stub per catch clause.

```text
source ─ oxc parser + semantic checks ─▶ AST ─ scope resolution ─ code generation ─ peephole fusion ─▶ Module
```

`Compile` and `CompileWasm` are for tools that want the bytecode itself; the executor calls them on its own.
`DebugInfo::Record` also keeps statement positions and local variable names for a debugger (`Code::debug`).

## How it runs

- An explicit frame stack (no host recursion); all frames share one register file; captured bindings live in the
  heap-allocated `Env` chain
- Exceptions: each frame has a dynamic handler stack; a throw pops this frame's handler, otherwise unwinds to the caller
- Inline caches (`ic.rs`) for property reads, writes and property additions, keyed by shape address
- Sliced execution: `Executor::eval` runs at most a fixed number of instructions per slice, parks the state under a root,
  lets the heap collect, and continues
- A `Tier` hook lets a JIT (`j8jit`) take over hot functions and loops

An `Executor` serves one isolate: it holds the loaded functions, and closures on the heap point back to them by `FuncId`.

## Usage

```rust
let mut executor = j8executor::Executor::default();
let result = executor.eval(&mut isolate, &cx, &j8framework::Source { text: "1 + 2", file: "a.js" })?;
```

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
