# 字节码：JS 与 WebAssembly 共用的一套指令

`crates/j8bytecode` 只定义代码本身；JS / WebAssembly ⇒ 代码是[编译器](compiler.md)的事。它是 j8 的**依赖根**：
不依赖任何其他 j8 crate（只用 `j8macros` 的过程宏生成表格）。

指令集在 [Discussion #153](https://github.com/0x00-Community/j8/discussions/153) 里定下，取代了 0.6 及以前用的
V8 Ignition 字节码：Ignition 是累加器式、变长指令；j8 要的是一种定长的三地址形式，JS 和 WebAssembly 共用，
解释器和 JIT 读法一致。

## 指令字

每条指令是一个 64 位字（`Insn`），字段位置固定不动：

```text
63          48 47          32 31          16 15    4 3   2 1    0
[     b:16    ][     a:16    ][     d:16    ][op:12 ][fmt ][tier ]
```

格式只决定一个字段是寄存器还是立即数的一部分：

| 格式 | 文本操作数 | 字段 |
|---|---|---|
| `R` | `d, a, b` | 三个 16 位字段 |
| `I` | `d, a, imm16` | `b` 是有符号立即数 |
| `B` | `a, b, off16` | `d` 是有符号跳转偏移，以指令计、从跳转指令自身算起 |
| `U` | `d, imm32` | `a`（低半）与 `b`（高半）拼成 32 位立即数 |

运算比格式多需要一个输入时，`d` 既是那个输入也是结果。

## 操作码与扩展

`Op` 在 `src/isa.rs` 里逐个手写，一个变体一个运算；`#[j8macros::isa]` 把每个变体上的 `#[op(...)]` 生成为表格
（`Op::spec()`：格式、扩展、档位、反馈种类、是否安全点、助记符、操作数种类）以及 `Op::from_wasm()`，即一个
WebAssembly 操作码对应的运算。操作码跨版本稳定，每个扩展占一段（`Ext`）：

| 扩展 | 操作码 | 内容 |
|---|---|---|
| `Base` | `0x000–0x1ff` | 移动、常量、整数运算、比较跳转、调用：JS 与 WebAssembly 共用 |
| `J` | `0x200–0x5ff` | JS 语义：属性、全局、上下文、闭包、迭代器、生成器 |
| `F` | `0x600–0x7ff` | 浮点 |
| `M` | `0x800–0x9ff` | 线性内存与表 |
| `G` | `0xa00–0xbff` | WebAssembly GC |
| `V` | `0xc00–0xeff` | SIMD |
| `E` | `0xf00–0xfff` | 异常 |

## 档位

最低两位决定一条指令按哪种语义执行；把受守护的指令改写，只改这个字段。

| 档位 | 后缀 | 语义 |
|---|---|---|
| generic | 无 | 完整 JS 语义 |
| guarded | `.g` | 带回退的推测；守护失败就改写这条指令 |
| raw | `.r` | 类型已证明，没有守护；与 WebAssembly 共用（`add.r` 就是 `i32.add`） |

JS 编译器出 generic 档，WebAssembly 编译器出 raw 档。

## 寄存器与帧

没有累加器的寄存器机。一个函数的寄存器是值栈上的一段窗口：

```text
r0        被调函数
r1        receiver（this）
r2 …      声明的形参
之后      局部变量与临时值，直到 Code::registers
```

调用用 Lua 式窗口：被调函数在 `base`，receiver 在 `base + 1`，实参紧随其后；被调函数的帧从这段窗口开始，结果写到
指令指定的寄存器。上下文和其他值一样放在寄存器里：闭包的上下文用 `ctx.of` 读出，进入带上下文的作用域就把新上下文
放进一个寄存器，离开时不再用那个寄存器即可。

## 反馈

操作码声明了反馈种类（`FeedbackKind`）的指令有一个反馈项：`Property`（形状、槽、持有者、迁移）、`Global`、
`Call`、`TypeHistory`（操作数与结果类型、溢出）、`LoopCounter`、`Allocation`。反馈项不存在代码里：执行器加载函数
时分配，[JIT](jit.md) 据此推测。

安全点是在 generic / guarded 档可能分配、调用、抛出或去优化的指令（raw 档从不会）。`Code::kinds` 列出有寄存器存着
未装箱标量的安全点，GC 扫描时跳过这些寄存器。

## 编译结果的形状

| 类型 | 内容 |
|---|---|
| `Unit` | 一个脚本、模块或 eval 的全部函数；`Unit::MAIN` 是顶层 |
| `Function` | 名字、种类（`FunctionKind`）、是否严格、`length`、作用域信息、源码范围、代码 |
| `Code` | 指令、常量池、异常处理表、源码位置、调试表、参数 / 寄存器个数、安全点种类 |
| `Constant` | 字符串、数、BigInt、函数、作用域信息、对象 / 数组 / 类样板、模板对象、跳转表、WebAssembly 常量…… |
| `HandlerEntry` | `[start, end)`（以指令计）、处理位置、上下文寄存器、捕获预测 |

`Runtime`、`Intrinsic`、`NativeContextIndex`、`FunctionKind`、`ScopeType`、`VariableMode`（`src/v8.rs`）是编译器与
执行器仍共用的 V8 概念，手写列出，只收 j8 用到的。

## 文本形式

`Asm::print` 与 `Asm::parse` 可以往返。档位是助记符后缀；操作数按种类（`Arg`）书写：`r12`、`-5`、`#12`（常量池
下标）、`2`（个数），跳转目标写标签或 `.+3` / `.-2`。

```js
function add(a, b) { return a + b; }
let s = 0;
for (let i = 0; i < 10; i++) s = add(s, i);
s
```

编译结果（用 `J8_LIST=<文件或源码> cargo test -p j8compiler list -- --ignored --nocapture` 打印）：

```text
== 0  params=0 registers=10
  #0 Declarations([GlobalDeclaration { name: "add", function: Some(1) }])
  #1 String("add")
  ctx.of     r2, r0          ; 脚本上下文
  lk         r4, #0
  mov        r5, r0
  call.rt    23, 2, r4       ; DeclareGlobals：声明顶层函数 add
  li         r4, 0
  st.ctx     r4, r2, 2       ; let s = 0（顶层 let 放在脚本上下文里）
  li         r4, 0           ; i = 0，放寄存器 r4
L7:
  jlt.ri     r4, 10, L9      ; 与立即数比较并跳转
  j          L17
L9:
  ld.global  r6, #1          ; 被调函数……
  undef      r7              ; ……receiver 为 undefined……
  ld.ctx     r8, r2, 2
  mov        r9, r4          ; ……两个实参：调用窗口 r6…r9
  call       r5, 2, r6
  st.ctx     r5, r2, 2
  addi       r4, r4, 1
  jloop      L7              ; 回跳：计数，OSR 从这里切入
L17:
  ld.ctx     r3, r2, 2
  ret        r3
== 1 add params=2 registers=6
  ctx.of     r4, r0
  add        r5, r2, r3      ; a + b：形参是 r2、r3
  ret        r5
```
