<a id="top"></a>
<div align="center">

# j8

### 用 Rust 重写 V8.
**字节码解释器 + JIT + 并行回收的堆 ([paragc](https://crates.io/crates/paragc)).**

[![Rust](https://img.shields.io/badge/Rust-100%25-orange?style=for-the-badge&logo=rust)](https://www.rust-lang.org)
[![test262](https://img.shields.io/badge/test262-46%2C129%20%E9%80%9A%E8%BF%87-success?style=for-the-badge)](#test262)
[![License](https://img.shields.io/badge/License-BSD--3--Clause-brightgreen?style=for-the-badge)](#许可证)

[English](README.md) · 简体中文

</div>

---

## j8 是什么

用 Rust 写的 JavaScript 引擎, 分层同 V8:

- **字节码:** 所有 JS (含 `eval`、`Function`) 先编成定长三地址字节码, 与 WebAssembly 共用同一套指令; 没有 AST 解释层.
- **JIT:** 热函数和热循环建成推测式 SSA 图, 出 x86-64 / AArch64 机器码.
- **堆:** [paragc](https://crates.io/crates/paragc); 没有 `'static`, 没有全局状态.
- **解析:** oxc.

核心 ECMAScript 已覆盖, [PLAN.md](PLAN.md) 列为不做的除外 (Temporal 等).
`Intl` (Collator、NumberFormat、DateTimeFormat、PluralRules、ListFormat、Segmenter、Locale、RelativeTimeFormat、DisplayNames、DurationFormat) 是可选的 `intl` feature, 基于 ICU4X.

| 项目 | 结果 |
| --- | --- |
| test262 基线 | **46,499** 条通过, 解释器与 JIT 都跑, 不许回归 |
| 对 V8 jitless | 不开 JIT, 耗时 **2.4×** |
| 对 V8 (带 JIT) | 耗时 **3.0×** |

耗时是 [samples/benchv8](samples/benchv8/benchmark.md) 里 11 个基准的几何平均, 每个取十次里最短的一次: j8 0.7.3 对 V8 152.2, x86-64 (Xeon Platinum 8269CY), 2026-12-23. 0.8.0-stage.1 尚未重测.

## 安装

j8 0.8 用 stable Rust 即可编译；仓库自身用 1.101.0。在 nightly 上解释器用尾调用逐条往下跳，在 stable 上用循环。0.8.0-stage.1 是预发布版, 写明版本 Cargo 才会用它; 不写版本, 装到的是最后一个 0.6。

```sh
cargo add j8@=0.8.0-stage.1                                    # 执行器 + 内建对象 + 标准平台
cargo add j8@=0.8.0-stage.1 --features jit                     # 加 JIT, 自动认目标架构
cargo add j8@=0.8.0-stage.1 --features intl                    # 加 Intl 与 Date 的宿主时区 (ICU4X 的代码与数据, 约 17 MB)
cargo add j8@=0.8.0-stage.1 --no-default-features --features executor   # 只要执行器, 不带内建对象和平台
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

把 Rust 类型绑成 JS: `#[j8::class]` / `#[j8::object]` / `#[j8::function]`, 见 [crates/j8macros/USAGE.md](crates/j8macros/USAGE.md).
写宿主: [EMBEDDING.md](EMBEDDING.md). 内部原理: [j8 之书](https://j8.0x00.community).

## 0.8.0-stage.1 已知问题

- arm64 上, 机器码可能丢掉 64 位值的高 32 位, 算出错误的结果 ([#271](https://github.com/0x00-Community/j8/issues/271)). 是在 WebAssembly 里发现的, 随机程序约 2,000 个里有 1 个. 解释器和 x86-64 不受影响; 在 arm64 上要求结果可靠时, 请不要开 JIT.
- 编译后的代码调用 `map`、`forEach`、`replace` 等许多内建函数时, 回调里产生的垃圾要等调用结束才回收 ([#207](https://github.com/0x00-Community/j8/issues/207)).
- 用到 `arguments` 的函数不会整个编译, 比不用它的慢很多. 带剩余参数 (`...rest`) 的函数, 要调用它的函数也编译了, 且它小到能编进去, 才快.
- 抛出时会离开机器码: 大多数圈都抛出的循环, 速度和解释执行一样.
- 反复中途退出机器码的函数, 可能比解释器还慢.
- 宿主回调里的 panic 若从编译后的代码调用, 会中止整个进程 ([EMBEDDING.md](EMBEDDING.md) 5.9).
- 同一 agent 的第二个 realm 载入代码后, 该 isolate 的 JavaScript 不再编译; WebAssembly 照常编译.
- `arch-riscv` 能编译, 但从没运行过.

## 快速开始

```sh
J8_LIST='let s = 0; for (let i = 0; i < 10; i++) s += i; s' cargo test -p j8executor list -- --ignored --nocapture
cd samples/benchv8 && cargo run --release                   # 和 V8 对比的基准
```

## 结构

| crate | 职责 |
|---|---|
| `j8` | 根包: 按 feature 重新导出下面各 crate, 以及绑定宏 |
| `j8framework` | 核心类型与 trait: `Isolate`、`Scope`、`Context`、`Value`、`Platform`、`Intrinsics`, JS 运算语义 |
| `j8bytecode` | JS 与 WebAssembly 共用的指令集, 文本汇编 / 打印 |
| `j8executor` | JS / WebAssembly ⇒ 字节码, 字节码执行器、事件循环 |
| `j8jit` | JIT 层 |
| `j8builtins` | 内建对象 |
| `j8platform` | `DefaultPlatform`: 线程池、时钟 |
| `j8binding` / `j8macros` | Rust ⇄ JS 绑定、Node-API |
| `j8lockfree` | 无锁数据结构 |

`samples/*` 是独立的包, 依赖已发布的 `j8`. dune（基于 j8 的 Node 兼容运行时）在独立仓库: [0x00-Community/dune](https://github.com/0x00-Community/dune).

## test262

```sh
git submodule update --init
cargo test --release --test test262                          # 跑基线 (tests/test262.passing), 掉一条就失败
cargo test --release --test test262 -- built-ins/Math         # 只跑某些目录
J8_TEST262_JIT=1      cargo test --release --test test262     # 每个函数都走 JIT
J8_TEST262_JIT=bg64   cargo test --release --test test262     # 调用或循环满 64 次后在后台编译
J8_TEST262_VERBOSE=1  cargo test --release --test test262 -- <path>   # 列出失败原因
J8_TEST262_UPDATE=1   cargo test --release --test test262 -- <path>   # 结果写回基线
```

## WebAssembly 规范测试

`tests/wasm-testsuite` 是 [WebAssembly/testsuite](https://github.com/WebAssembly/testsuite) 子模块；顶层的 `.wast`
文件就是 WebAssembly 3.0 核心（模块加断言共 65,244 条）。解释器（#70）全部通过：SIMD 与 relaxed SIMD、GC（struct、array、i31、类型转换、递归类型分组）和异常处理。

```sh
cargo test --release --test wasmspec                         # 跑基线 (tests/wasmspec.passing), 掉一条就失败
cargo test --release --test wasmspec -- simd_ i32            # 只跑文件名以这些开头的
J8_WASMSPEC_VERBOSE=1 cargo test --release --test wasmspec   # 列出失败的条目
J8_WASMSPEC_UPDATE=1  cargo test --release --test wasmspec   # 结果写回基线
J8_WASMSPEC_COLLECT=1 cargo test --release --test wasmspec   # 每条指令后做一次全量回收（检查 GC 根）
J8_WASM_JIT=1         cargo test --release --test wasmspec   # 每个函数第一次调用就走 wasm JIT
```

`WebAssembly` JS API 用 `tests/wasm-jsapi` 检查，这是 [WebAssembly/spec](https://github.com/WebAssembly/spec/tree/main/test/js-api)
的 JS API 测试（WPT `wasm/jsapi` 的上游），配一个精简的 testharness（`tests/wasmjsapi.harness.js`），每个文件单独一个进程：
1,185 个子测试过 1,150 个。
`j8::Runtime`（因而 dune）在每个 context 上装好 `WebAssembly`；开 JS JIT 时 wasm 也走 wasm JIT。

```sh
cargo test --release --test wasmjsapi                          # 基线（tests/wasmjsapi.passing）
J8_WASMJSAPI_VERBOSE=1 cargo test --release --test wasmjsapi   # 列出失败的子测试
J8_WASMJSAPI_UPDATE=1  cargo test --release --test wasmjsapi   # 结果写回基线
J8_WASMJSAPI_JIT=1     cargo test --release --test wasmjsapi   # 开 wasm JIT
```

## 约定

- 子模块私有 `mod`, 用 `pub use` 平铺导出; 不用 `pub mod`
- 不用 `static` / `'static` (枚举里的 `&'static str` 除外)
- 字符串反序列化后立即转枚举; 转换走 `From` / `TryFrom`
- 源码不写注释; 文档在各 README 和 j8 之书里

## 许可证

BSD-3-Clause.

<div align="center">

[回到顶部](#top) · [English](README.md)

</div>
