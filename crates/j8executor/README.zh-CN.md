# j8executor

[English](README.md) · **简体中文**

[j8](https://github.com/0x00-Community/j8) 的编译器和字节码执行器：把 JavaScript 与 WebAssembly 编成 `j8bytecode` 的三地址寄存器字节码并执行（`Executor<'p>`：`eval`，可续跑的
`start` / `resume`），并驱动 JS 事件循环（`EventLoop` / `EventLoopSet`）。

`WasmStore` 运行 WebAssembly：宿主函数 / 表 / 内存 / 全局、`instantiate`（导入链接、全局、表、内存、元素段和数据段、
start 函数）与 `invoke`。解释器每个函数只解码一次字节码，64 位寄存器槽放在同一个栈上（被调函数的帧从调用者的参数寄存器
开始，参数和结果都不拷贝），用显式帧栈，出错返回 `WasmTrap`。
会碰堆的调用都要传 isolate 的 `Mutation`（`Isolate::scope`）：struct、array 和异常是 paragc 对象（引用字段放 `WordSlot`），
表、引用型全局和元素段是挂在根上的格子，所以两次调用之间的回收会回收、搬动它们。类型下标按 store 规范化（相同的递归分组
共用编号），类型转换、`call_indirect` 和导入匹配都按它判断子类型。
实例、函数、表、内存、全局、tag 也都是堆对象，不可达就回收。

`WebAssembly<I>` 包住任意 `Intrinsics`，再装上 `WebAssembly` 命名空间：`validate` / `compile` / `instantiate`、`Module`、
`Instance`、`Memory`（`buffer` 直接指向线性内存，扩容时旧的 buffer 被分离）、`Table`、`Global`、`Tag`、`Exception`、
`JSTag`、`CompileError` / `LinkError` / `RuntimeError`、`wasm:js-string` 内建函数和导入字符串常量。JS 异常以 `JSTag`
异常穿过 wasm；wasm 的 GC 对象到 JS 是不透明对象。

## 编译器

JavaScript 用 [oxc](https://oxc.rs) 解析。所有 JS 运行前都先过这里——脚本、ES 模块、动态代码（`eval`、`Function`）；不设 AST 解释层。

WebAssembly 走同一条路：`CompileWasm::compile_wasm` 用 [wasmparser](https://crates.io/crates/wasmparser)
（WebAssembly 3.0 特性）校验二进制模块，把每个函数体编成 j8 的 WebAssembly 寄存器字节码（`j8bytecode::WasmModule`）。
操作数栈的每个槽是局部变量之上的固定寄存器，所以块的结果本来就在该在的位置，只有跳转需要搬值。`local.get` 压的是对局部变量的
引用而不是拷贝（只在控制流、调用或写这个局部变量之前才落地成拷贝），紧跟在一条指令后的 `local.set` 直接把那条指令的目的改成局部变量。常量表达式（全局 /
表的初值、段偏移和段元素）也编成小函数。类型保留递归分组和声明的父类型；`try_table` 编成处理表，每个 catch 子句一段落地代码。

```text
源码 ─ oxc 解析 + 语义检查 ─▶ AST ─ 作用域解析 ─ 生成代码 ─ 窥孔融合 ─▶ Module
```

`Compile` 和 `CompileWasm` 留给要字节码本身的工具；执行器自己会调用它们。`DebugInfo::Record` 另外为调试器记下语句位置和局部变量名
（`Code::debug`）。

## 怎么跑

- 显式帧栈（不靠宿主递归）；全部帧共用一个寄存器文件；被捕获的绑定放在堆上的 `Env` 链里
- 异常：每帧一个动态处理器栈；抛出时弹本帧的处理器，没有就展开到调用者
- 内联缓存（`ic.rs`）：属性读、写、加属性，按 shape 地址识别
- 分片执行：`Executor::eval` 每片最多跑固定条数，停下时把状态挂到根上、让堆回收，再接着跑
- `Tier` 钩子：JIT（`j8jit`）接管热函数与热循环

一个 `Executor` 只服务一个 isolate：它持有加载的函数，堆上的闭包按 `FuncId` 指回来。

## 用法

```rust
let mut executor = j8executor::Executor::default();
let result = executor.eval(&mut isolate, &cx, &j8framework::Source { text: "1 + 2", file: "a.js" })?;
```

## 许可

BSD-3-Clause，随 [j8](https://github.com/0x00-Community/j8) 一起。
