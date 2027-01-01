<a id="top"></a>
<div align="center">

# j8

### V8, rewritten in Rust.
**A bytecode interpreter, a JIT and a parallel garbage-collected heap ([paragc](https://crates.io/crates/paragc)).**

[![Rust](https://img.shields.io/badge/Rust-100%25-orange?style=for-the-badge&logo=rust)](https://www.rust-lang.org)
[![test262](https://img.shields.io/badge/test262-46%2C129%20passing-success?style=for-the-badge)](#test262)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-brightgreen?style=for-the-badge)](#license)

English · [简体中文](README.zh-CN.md)

</div>

---

## What is j8

A JavaScript engine in Rust, layered like V8:

- **Bytecode:** all JS (including `eval` and `Function`) compiles to fixed-width three-address bytecode, the same instruction set WebAssembly compiles to. There is no AST interpreter.
- **JIT:** hot functions and loops become a speculative SSA graph, emitted as x86-64 or AArch64 machine code.
- **Heap:** [paragc](https://crates.io/crates/paragc). There is no `'static` and no global state.
- **Parsing:** oxc.

Core ECMAScript is covered except what [PLAN.md](PLAN.md) puts out of scope (Temporal, …).
`Intl` (Collator, NumberFormat, DateTimeFormat, PluralRules, ListFormat, Segmenter, Locale, RelativeTimeFormat, DisplayNames, DurationFormat) is the opt-in `intl` feature, built on ICU4X.

| Check | Result |
| --- | --- |
| test262 baseline | **46,499** passing, interpreter and JIT, no regression allowed |
| vs V8 jitless | **2.4×** the time, without the JIT |
| vs V8 (with JIT) | **3.0×** the time |

The times are the geometric mean over the 11 benchmarks of [samples/benchv8](samples/benchv8/benchmark.md), the best of ten runs each: j8 0.7.3 and V8 152.2 on x86-64 (Xeon Platinum 8269CY), 2026-12-23. They have not been measured again for 0.8.0-stage.1.

## Install

j8 0.8 builds on stable Rust; the repository uses 1.101.0. On nightly the interpreter goes from instruction to instruction with tail calls, on stable with a loop. 0.8.0-stage.1 is a pre-release, which Cargo takes only when it is named; without the version it adds the last 0.6.

```sh
cargo add j8@=0.8.0-stage.1                                    # executor + builtins + standard platform
cargo add j8@=0.8.0-stage.1 --features jit                     # plus the JIT, for the architecture you build for
cargo add j8@=0.8.0-stage.1 --features intl                    # plus Intl and the host time zone for Date (ICU4X code and data, about 17 MB)
cargo add j8@=0.8.0-stage.1 --no-default-features --features executor   # only the executor: no built-ins, no platform
```

```rust
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

let platform = DefaultPlatform::default();
let mut isolate = Isolate::new(&platform, CreateParams::default());
let executor = Executor::default();
let cx = isolate.create_context(&Builtins);
let result = executor.eval(&mut isolate, &cx, &Source { text: "1 + 2 * 3", file: "a.js" })?;
isolate.enter(&cx, &executor, |scope| {
    let v = scope.local(&result);
});
```

Binding Rust types to JS: `#[j8::class]` / `#[j8::object]` / `#[j8::function]`, see [crates/j8macros/USAGE.md](crates/j8macros/USAGE.md).
Writing a host: [EMBEDDING.md](EMBEDDING.md). Internals: [the book](https://j8.0x00.community).

## Known issues in 0.8.0-stage.1

- On arm64, machine code can lose the upper half of a 64-bit value and give a wrong result ([#271](https://github.com/0x00-Community/j8/issues/271)). It was found in WebAssembly, in about 1 of 2,000 random programs. The interpreter and x86-64 are not affected; where results on arm64 matter, leave the JIT off.
- In compiled code, garbage made in a callback of `map`, `forEach`, `replace` and many other built-in functions is collected only after the call ([#207](https://github.com/0x00-Community/j8/issues/207)).
- A function that uses `arguments` is not compiled as a whole, and is much slower than one without. One with a rest parameter (`...rest`) is fast where its caller is compiled too and it is small enough to become part of that.
- What is thrown leaves machine code: a loop that throws in most of its rounds runs at the speed of the interpreter.
- A function that keeps leaving its machine code half-way can be slower than in the interpreter.
- A panic that leaves a callback of the host aborts the process when compiled code called it ([EMBEDDING.md](EMBEDDING.md), 5.9).
- Once a second realm of an agent loads code, the JIT is off for the JavaScript of that isolate; WebAssembly is still compiled.
- `arch-riscv` compiles, but has never been run.

## Quick start

```sh
J8_LIST='let s = 0; for (let i = 0; i < 10; i++) s += i; s' cargo test -p j8executor list -- --ignored --nocapture
cd samples/benchv8 && cargo run --release                   # benchmarks against V8
```

## Crates

| crate | Role |
|---|---|
| `j8` | Root package: re-exports the crates below by feature, plus the binding macros |
| `j8framework` | Core types and traits: `Isolate`, `Scope`, `Context`, `Value`, `Platform`, `Intrinsics`, JS operation semantics |
| `j8bytecode` | The instruction set shared by JS and WebAssembly, text assembler / printer |
| `j8executor` | JS / WebAssembly ⇒ bytecode, the bytecode executor, event loops |
| `j8jit` | The JIT tier |
| `j8builtins` | Built-in objects |
| `j8platform` | `DefaultPlatform`: thread pool, clock |
| `j8binding` / `j8macros` | Rust ⇄ JS bindings, Node-API |
| `j8lockfree` | Lock-free data structures |

`samples/*` are separate packages that depend on the published `j8`. dune, the Node-compatible runtime built on j8, lives in its own repository: [0x00-Community/dune](https://github.com/0x00-Community/dune).

## test262

```sh
git submodule update --init
cargo test --release --test test262                          # the baseline (tests/test262.passing), fails on any drop
cargo test --release --test test262 -- built-ins/Math         # some directories
J8_TEST262_JIT=1      cargo test --release --test test262     # with the JIT on every function
J8_TEST262_JIT=bg64   cargo test --release --test test262     # compiled in the background from 64 calls or rounds on
J8_TEST262_VERBOSE=1  cargo test --release --test test262 -- <path>   # why each test failed
J8_TEST262_UPDATE=1   cargo test --release --test test262 -- <path>   # write results back to the baseline
```

## WebAssembly spec tests

`tests/wasm-testsuite` is the [WebAssembly/testsuite](https://github.com/WebAssembly/testsuite) submodule; its top-level
`.wast` files are WebAssembly 3.0 core (65,244 directives). The interpreter (#70) passes all of them: SIMD and relaxed SIMD, GC
(structs, arrays, i31, casts, recursive type groups) and exception handling. So do the files of `legacy` (the first form of exceptions) and of
`proposals/threads`, apart from eight that say a module has one memory: isolates on several threads run instances over one shared
memory, which a `WasmMemoryHandle` carries from one to the other.

```sh
cargo test --release --test wasmspec                         # the baseline (tests/wasmspec.passing), fails on any drop
cargo test --release --test wasmspec -- simd_ i32            # files starting with these names
J8_WASMSPEC_VERBOSE=1 cargo test --release --test wasmspec   # list failing directives
J8_WASMSPEC_UPDATE=1  cargo test --release --test wasmspec   # write results back to the baseline
J8_WASMSPEC_COLLECT=1 cargo test --release --test wasmspec   # a full collection after every directive (checks GC roots)
J8_WASM_JIT=1         cargo test --release --test wasmspec   # every function through the wasm JIT on its first call
```

The `WebAssembly` JavaScript API is checked against `tests/wasm-jsapi`, the JS API tests of
[WebAssembly/spec](https://github.com/WebAssembly/spec/tree/main/test/js-api) (the upstream of WPT `wasm/jsapi`), run
with a small testharness (`tests/wasmjsapi.harness.js`), each file in its own process: 1,150 of 1,185 subtests pass.
`j8::Runtime` (and so dune) installs `WebAssembly` on every context; with the JS JIT on, wasm goes through the wasm JIT too.

```sh
cargo test --release --test wasmjsapi                          # the baseline (tests/wasmjsapi.passing)
J8_WASMJSAPI_VERBOSE=1 cargo test --release --test wasmjsapi   # list failing subtests
J8_WASMJSAPI_UPDATE=1  cargo test --release --test wasmjsapi   # write results back to the baseline
J8_WASMJSAPI_JIT=1     cargo test --release --test wasmjsapi   # with the wasm JIT
```

## Conventions

- Private `mod`s, flat `pub use` exports; no `pub mod`
- No `static` / `'static` (except `&'static str` in enums)
- Strings become enums right after deserialization; conversions go through `From` / `TryFrom`
- No comments in source files; documentation lives in the READMEs and the book

## License

BSD-3-Clause.

<div align="center">

[Back to top](#top) · [简体中文](README.zh-CN.md)

</div>
