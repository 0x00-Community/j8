<a id="top"></a>
<div align="center">

# j8

### 用 Rust 重写 V8.
**字节码解释器 + JIT + 并行回收的堆 ([paragc](https://crates.io/crates/paragc)).**

[![Rust](https://img.shields.io/badge/Rust-100%25-orange?style=for-the-badge&logo=rust)](https://www.rust-lang.org)
[![test262](https://img.shields.io/badge/test262-43%2C983%20%E9%80%9A%E8%BF%87-success?style=for-the-badge)](#-test262)
[![License](https://img.shields.io/badge/License-MIT-brightgreen?style=for-the-badge)](#-许可证)

[🇺🇸 English](README.md) · **🇨🇳 简体中文**

</div>

---

## ⚡ j8 是什么

用 Rust 写的 JavaScript 引擎, 分层同 V8:

- **字节码:** 所有 JS (含 `eval`、`Function`) 先编成 V8 Ignition 字节码, 逐字节一致; 没有 AST 解释层.
- **JIT:** 热函数和热循环建成推测式 SSA 图, 出 x86-64 / AArch64 机器码.
- **堆:** [paragc](https://crates.io/crates/paragc); 没有 `'static`, 没有全局状态.
- **解析:** oxc.

核心 ECMAScript 已覆盖, [PLAN.md](PLAN.md) 列为不做的除外 (Temporal、ShadowRealm 等).
`Intl` (Collator、NumberFormat、DateTimeFormat、PluralRules、ListFormat、Segmenter、Locale、RelativeTimeFormat、DisplayNames、DurationFormat) 是可选的 `intl` feature, 基于 ICU4X.

| 项目 | 结果 |
| --- | --- |
| test262 基线 | **43,983** 条通过, 解释器与 JIT 都跑, 不许回归 |
| 对 V8 jitless | 耗时 **0.4×** (11 个基准几何平均) |
| 对 V8 (带 JIT) | 耗时 **1.1×**, 见 [benchmark.md](samples/benchv8/benchmark.md) |

## 📦 安装

```sh
cargo add j8                                    # 执行器 + 内建对象 + 标准平台
cargo add j8 --features jit                     # 加 JIT (x86-64 Unix / Windows、AArch64 Linux)
cargo add j8 --features intl                    # 加 Intl 与 Date 的宿主时区 (ICU4X 数据, 约 7 MB)
cargo add j8 --features crossheap               # Linux: 跨进程共享堆对象
cargo add j8 --no-default-features --features compiler   # 只要 JS ⇒ 字节码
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

把 Rust 类型绑成 JS: `#[j8::class]` / `#[j8::object]` / `#[j8::function]`, 见 [crates/macros/USAGE.md](crates/macros/USAGE.md).
写宿主: [EMBEDDING.md](EMBEDDING.md). 内部原理: [j8 之书](https://j8.app238.com).

## 🚀 快速开始

```sh
cd samples/workerd && cargo run -- examples/counter.js --bind COUNTER=Counter --request "GET /c/inc?name=a"
cd samples/j8bcdbg && cargo run -- compile -e 'let s = 0; for (let i = 0; i < 10; i++) s += i; s'
cd samples/benchv8 && cargo run --release                   # 和 V8 对比的基准
```

## 🧱 结构

| crate | 职责 |
|---|---|
| `j8` | 根包: 按 feature 重新导出下面各 crate, 以及绑定宏 |
| `j8framework` | 核心类型与 trait: `Isolate`、`Scope`、`Context`、`Value`、`Platform`、`Intrinsics`, JS 运算语义 |
| `j8bytecode` | Ignition 字节码, 编码 / 解码 (表格从 V8 头文件生成) |
| `j8compiler` | JS ⇒ 字节码 |
| `j8executor` | 字节码执行器、事件循环 |
| `j8jit` | JIT 层 |
| `j8builtins` | 内建对象 |
| `j8platform` | `DefaultPlatform`: 线程池、时钟 |
| `j8binding` / `j8macros` | Rust ⇄ JS 绑定 |
| `j8napi` | Node-API |
| `j8taskqueue` / `j8lockfree` | 无锁任务队列与数据结构 |

`samples/*` 是独立的包, 依赖已发布的 `j8`. dune（基于 j8 的 Node 兼容运行时）在独立仓库: [0x00-Community/dune](https://github.com/0x00-Community/dune).

## 📜 test262

```sh
git submodule update --init
cargo test --release --test test262                          # 跑基线 (tests/test262.passing), 掉一条就失败
cargo test --release --test test262 -- built-ins/Math         # 只跑某些目录
J8_TEST262_JIT=1      cargo test --release --test test262     # 每个函数都走 JIT
J8_TEST262_VERBOSE=1  cargo test --release --test test262 -- <path>   # 列出失败原因
J8_TEST262_UPDATE=1   cargo test --release --test test262 -- <path>   # 结果写回基线
```

## 🧪 WebAssembly 规范测试

`tests/wasm-testsuite` 是 [WebAssembly/testsuite](https://github.com/WebAssembly/testsuite) 子模块；顶层的 `.wast`
文件就是 WebAssembly 3.0 核心（模块加断言共 65,244 条）。解释器（#70）全部通过：SIMD 与 relaxed SIMD、GC（struct、array、i31、类型转换、递归类型分组）和异常处理。

```sh
cargo test --release --test wasmspec                         # 跑基线 (tests/wasmspec.passing), 掉一条就失败
cargo test --release --test wasmspec -- simd_ i32            # 只跑文件名以这些开头的
J8_WASMSPEC_VERBOSE=1 cargo test --release --test wasmspec   # 列出失败的条目
J8_WASMSPEC_UPDATE=1  cargo test --release --test wasmspec   # 结果写回基线
J8_WASMSPEC_COLLECT=1 cargo test --release --test wasmspec   # 每条指令后做一次全量回收（检查 GC 根）
J8_WASMSPEC_JIT=1     cargo test --release --test wasmspec   # 每个函数第一次调用就走 wasm JIT
```

`WebAssembly` JS API 用 `tests/wasm-jsapi` 检查，这是 [WebAssembly/spec](https://github.com/WebAssembly/spec/tree/main/test/js-api)
的 JS API 测试（WPT `wasm/jsapi` 的上游），配一个精简的 testharness（`tests/wasmjsapi.harness.js`），每个文件单独一个进程：
1,111 个子测试过 1,053 个。
`j8::Runtime`（因而 dune）在每个 context 上装好 `WebAssembly`；开 JS JIT 时 wasm 也走 wasm JIT。

```sh
cargo test --release --test wasmjsapi                          # 基线（tests/wasmjsapi.passing）
J8_WASMJSAPI_VERBOSE=1 cargo test --release --test wasmjsapi   # 列出失败的子测试
J8_WASMJSAPI_UPDATE=1  cargo test --release --test wasmjsapi   # 结果写回基线
J8_WASMJSAPI_JIT=1     cargo test --release --test wasmjsapi   # 开 wasm JIT
```

不可信模块在这些限制内运行（`tests/wasm_memory.rs`）：

- **内存大小。** 一块内存最多到 JS API 的实现限制：32 位 65,536 页（4 GiB），64 位 262,144 页（16 GiB），不管模块声明的
  最大值是多少。超过限制或分配器给不出的内存按规范允许的方式失败，进程照常运行：`new WebAssembly.Memory` 和
  `Memory.prototype.grow` 抛 `RangeError`，`memory.grow` 返回 -1，内存拿不到的模块实例化时抛 `RangeError`。嵌入方用
  `WasmMemory::try_new` 和 `WasmStore::try_host_memory` 这两个可失败的构造。
- **终止。** 解释器每 1024 次循环回边和调用检查一次 isolate 的终止标志，wasm JIT 在函数入口和循环头做同样的检查，
  所以 `terminate()` 停下在循环或（尾）调用链里打转的 guest，和停下 JS 的 `for (;;) {}` 一样：返回
  `Error::Terminated`，任何处理器都捕获不到（`tests/terminate.rs`）。
- **堆上限。** 内存的字节和 GC 堆、缓冲区一起计入 isolate 的堆上限（`EventLoop::set_heap_limit`），或者计入单独的额度
  （`EventLoop::set_heap_room`），不管内存是从 JS 创建、增长，还是由 `memory.grow` 增长。会超过的先问上限回调，仍然不够就像
  分配器给不出内存那样失败，isolate 照常运行。wasm 调用里产生的垃圾在返回前回收不了，这时上限按两倍判断
  （`tests/heap_limit.rs`、`tests/buffer_memory.rs`）。

## ✍️ 约定

- 子模块私有 `mod`, 用 `pub use` 平铺导出; ⛔ `pub mod`
- ⛔ `static` / `'static` (枚举里的 `&'static str` 除外)
- 字符串反序列化后立即转枚举; 转换走 `From` / `TryFrom`
- 源码不写注释; 文档在各 README 和 j8 之书里

## 📄 许可证

MIT.

<div align="center">

[⬆️ 回到顶部](#top) · [🇺🇸 English](README.md)

</div>
