# JIT：推测式优化层

`crates/j8jit` 是 j8 的 JIT（x86-64 Unix 和 Windows、AArch64 Linux）。它实现执行器的 `Tier`：热函数与热循环依据内联缓存的反馈建成**推测性的
SSA 图**，优化后出 x86-64 或 AArch64 机器码，在解释器的帧上直接跑；推测落空就**去优化**回解释器。

```text
热函数 / 热循环 ─ build（字节码 + 内联缓存 ⇒ 推测图）─ opt ─ stitch（mliruno 片段）─▶ 机器码，跑在解释器的帧上
守卫失败 ─▶ j8_deopt 重建解释器帧；留下的提示决定下次怎么编
```

j8 的路线是**跳过基线编译器、直接做推测式优化层**（内联、逃逸分析、去优化、OSR），目标是在常用基准上追上带 JIT 的 V8。

## 打开它

```rust,ignore
use std::rc::Rc;
let executor = j8executor::Executor::default().with_tier(Rc::new(j8jit::Jit::default()));
```

- `dune --jit`、`J8_TEST262_JIT=1`（test262 开着 JIT 跑同一份基线）打开它；
- `Jit::from(n)` 设热度阈值（缺省 `Jit::THRESHOLD` = 64），0 表示每个函数第一次调用就编；
- 调试环境变量：`J8_JIT_LOG`（编译与去优化日志）、`J8_JIT_IR`（打印图）、`J8_JIT_BIN=<目录>`（把机器码写成文件）。

## 三种入口

| `Kind` | 什么时候 | 怎么跑 |
|---|---|---|
| `Enter` | 解释器调用一个热函数 | 在解释器给它建的帧上跑 |
| `Osr(at)` | 循环头 `at` 回跳得够多 | 在当前帧上从循环中途切进去 |
| `Native(n)` | 已编译代码调用已编译代码 | 经被调者的蹦床（trampoline）直接调，**不建解释器帧** |

普通函数（非类构造器、非 `new` 调用、形参不超过 3 个）编成 native 入口：参数放寄存器，int32 结果经第二个返回寄存器
不装箱地传回。每个函数有一个蹦床 `jmp [rip + cell]`（AArch64 上是 `ldr x16, cell; br x16`）：有机器码时指向机器码，否则指向解释器。

脚本 / eval 的顶层代码只跑一次，进入时不编，只编它里面的热循环（OSR）。

## build：字节码 ⇒ 推测图

`j8graph` 对字节码做**抽象解释**：为每个解释器寄存器记下它当前对应的 IR 值，同时依据内联缓存看到的东西推测。

- **数先当 int32**，带守卫；守卫失败会留下提示，下次编译那里用 double；
- **内联小函数**：已知的小函数调用直接内联（深度上限 4，函数体不超过 80 条指令，递归最多展开 2 层），
  去优化时连被内联的帧一起重建；别的调用走已编译代码或运行时；
- **对象先虚拟化**：这里新建的对象字段只记在编译器里，直到有谁需要对象本身才真正分配（逃逸分析）；
- **上下文槽**读写都留在值里，只在别人可能看到时才写回；
- **OSR 进来的循环剥一次皮**：一轮分配、下一轮就替换掉的东西根本不会存在。

字节码按区域（`Region`）走，每个区域内的块按顺序：前向边总是指向还没走过的块，所以一个块的状态就是它所有前驱的
合并；循环头对回边做推测（所有活跃值都有 phi），回边不一致就带着提示重新走（最多 12 次）。

`cfg.rs` 给出块、循环与活跃性，范围是帧的寄存器（`r0 … r(R-1)`，与解释器同一段窗口），依据是每条指令的操作数
种类声明的读写。

## IR

`ir.rs`：SSA 形式的基本块，每条指令是一个值，带表示（`Rep`：int32、double、word……）。

```text
Block { phis…, insts…, terminator }      terminator 是 Jump / Branch / Return / Deopt
Inst  { op, rep }                        操作数是值的编号
FrameState { func, pc, slots…, parent }  守卫处每个解释器寄存器存着什么（虚拟对象也算）
```

几类典型的 `Op`：

| 类别 | 例子 |
|---|---|
| 常量与参数 | `I32`、`F64`、`Word`、`Param`、`Callee`、`Phi` |
| 算术 | `Int(op, a, b, fs)`（可能溢出时带帧状态）、`Float`、`IntToFloat` |
| 装箱 / 拆箱 | `BoxInt`、`BoxFloat`、`UnboxInt(v, fs)`（守卫：是 int32 且不是 −0）、`UnboxFloat` |
| 守卫 | `CheckObject`、`CheckShape`、`CheckFunc`（闭包跑的是某个函数）、`CheckNotHole` |
| 内存 | `LoadWord`、`LoadPtr`、`StoreCell`（必要时带写屏障）、`ContextCell` |
| 调用 | `Call(helper, …)`（运行时函数）、`CallJit`（调已编译代码） |

每个守卫带一个 `FrameState`：失败时解释器从哪条指令、以什么寄存器内容继续。

## opt 与拼接

- `opt.rs`：只选一个值的 phi 去掉，没人用的指令去掉；
- 循环不变量外提（LICM）、跨循环的路径事实、常数取模变乘法等在构建与优化中完成；
- `j8codegen/src/stitch.rs`：**图 ⇒ 片段拼接出的机器码**。图里每种指令有一个模板：`llvm` 方言的 `llvm.func @…(%ctx, %fp) attributes {stencil}`，
  不知道的东西写成对 `@hole.k`（常量）、`@slot.k`（帧槽偏移）、`@jump.k`（去优化出口）的调用。每个进程一次：模板由
  [mliruno](https://crates.io/crates/mliruno) 解析，走 `builtin.module(llvm.func(canonicalize, cse))`，再经 j8jit 的 x86-64
  （`x86_64.rs`）或 AArch64（`aarch64.rs`）后端：在每个模板里分配寄存器（`live.rs`），记下空位在哪（`stencil.rs`）。之后编一个
  函数就是按指令拷贝片段、填空位；`asm.rs`（`asm/x64.rs` 或 `asm/a64.rs`）出片段之间的胶水（序言、尾声、去优化桩）。
  没有第二个代码生成器：片段覆盖不了的图留给解释器。

守卫跳到冷桩：把帧状态里的值存进 `Ctx::BUF`，调 `j8_deopt`。

## 运行时

`runtime.rs`：机器码调用和读取的东西。

```text
Ctx  +0 预算  +8 待处理  +16 全局对象  +24 脚本作用域  +32 Object.prototype  +40 返回值  +48 返回 pc
     +64 深度  +72 深度上限  +80 纪元  +88 未命中  +96 栈底线  +120 String.prototype
     +144 ARGS（16 个字）  +272 BUF（去优化的值）
```

- `j8_helper`：慢路运行时函数（属性访问、分配、各种运算的通用路径）；
- `j8_poll`：循环里定期检查预算、终止与中断请求；有请求时在检查点去优化、交给解释器处理，和解释器一样能被事件循环打断；
- `j8_deopt`：去优化入口；
- 可执行内存在 Unix 上用 `mmap` 分配，在 Windows 上用 `VirtualAlloc`。

## 去优化与学习

守卫失败时，`j8_deopt` 按帧状态重建解释器帧（包括内联掉的被调者），解释器接着跑。JIT 按失败原因留下提示：

| 原因 | 提示 |
|---|---|
| int32 推测失败 | 那里下次用 double（`HINT_FLOAT`） |
| 类型 / shape 不符 | 那里下次走通用路径（`HINT_GENERIC`） |
| 被调函数不是推测的那个 | 不内联 + 通用（`HINT_NO_INLINE`） |
| 遇到 JIT 不编的字节码 | 被内联的调用下次不内联；函数自己的代码就此放弃 |

失败的那份机器码作废，下次热起来再按提示重编。一个函数去优化 24 次后 JIT 放弃它，以后一直解释。

## MLIR 那条路

`Compiler`（`compile.rs`）就是单独拿出来的这个前端：`Compiler::emit` 用 mliruno 解析 `llvm` 方言的模块，跑同一条管线，
交给一个 `Backend`（`X86_64Emit` 能编整个函数，不只是片段），不需要 LLVM。

## WebAssembly

WebAssembly 编成同一套字节码，也走**同一个建图器**（`j8graph` 的 `Builder`）：块、循环、汇合、回边是共用的，只有单条指令
的翻译各写一份（JS 在 `build.rs`，WebAssembly 在 `wasm.rs`）。它的类型是已知的，所以不推测、不去优化；IR 直接携带标量
字节码指令（`Op::Scalar`）。内存 0 的基址与长度、数值全局量的地址与值，是建图器在函数寄存器后面加的寄存器。

图由 `j8codegen` 的 `lower.rs` 变成 `llvm.func`（phi 是块参数），再经 mliruno 整函数编译，目前只在 AArch64 上。JS 的图还走
上面的拼接。
