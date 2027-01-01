# 编译器：JS ⇒ 字节码

`j8executor` 的编译器（`src/compiler`）把 JavaScript 编成 [j8 字节码](bytecode.md)（`j8bytecode::Unit`），用 [oxc](https://oxc.rs) 解析。
**所有 JS 运行前都先过这里**——脚本、ES 模块、动态代码（`eval`、`Function`）。j8 不设 AST 解释层。

```text
源码 ─ oxc 解析 + 语义检查 ─▶ AST ─ 作用域解析 ─▶ js/（目标驱动的代码生成）─ Emitter ─▶ Unit
```

## 文件

| 文件 | 内容 |
|---|---|
| `scope.rs` | 每层作用域声明了哪些名字（`Decls`），哪些绑定被内层函数捕获（`Resolver`） |
| `js/mod.rs` | 编译器状态、函数与作用域层；`Unit` 的 `Compile` 实现 |
| `js/stmt.rs`、`expr.rs`、`call.rs`、`class.rs`、`func.rs`、`iter.rs`、`pattern.rs`、`names.rs` | 语句、表达式、调用、类、函数体与生成器、迭代、解构、名字解析 |
| `lazy.rs` | 延后到调用时才编译的函数 |
| `emit.rs` | 编码一个函数：寄存器、标签、常量池、处理表、位置 |
| `completion.rs`、`layout.rs`、`flavor.rs`、`eval.rs` | 完成值、模块变量布局、函数种类、直接 eval 调用点 |
| `wasm.rs`、`wasm/` | WebAssembly ⇒ 同一套指令 |

代码生成是**目标驱动**的：`expr(e, dst)` 把 `e` 的值留在 `dst`，`value(e)` 留在它自己选的寄存器，`effect(e)`
不留值。

## 函数在被调用时才编译

脚本整个解析、检查一遍，只编译顶层代码。里面的函数（包括箭头函数和方法）先**延后**：单元里有它的名字、`length`、种类和在源码里的位置，
但没有代码；`lazy.rs` 记下它周围的名字各绑在哪里（`Outside`），`this`、`super` 和类的私有名字也在内。第一次调用时重新解析这一段并编译，它里面的函数再照样延后。
`FuncId` 不变，所以之前建的闭包察觉不到。共用一个 `CodeCache` 的 isolate 共用编好的代码。

延后不划算的直接编译：不到 80 字节的、写完当场就调用的、占了大半源码的（打包产物的外壳）。类的构造函数和字段初始化、
含直接 `eval` 的脚本、eval 代码，以及接着调试器时的全部代码，也直接编译。

早期错误仍在加载脚本时报；只有字节码本身的上限（65536 个寄存器或常量）要到调用时才报，是 `SyntaxError`。

## 解析与早期错误

oxc 解析出 AST，再用 `oxc_semantic` 做语义检查。规范要求的**早期错误**（重复声明、非法的 `break` 目标、
严格模式下的禁用写法……）在这里报 `SyntaxError`；正则字面量也在解析时校验。j8 还不支持的写法报
`Error::Unsupported`，带 `文件:行:列`。

## 变量放哪里

和 V8 一样，变量按「谁会看到它」决定位置：

| 变量 | 位置 | 字节码 |
|---|---|---|
| 函数自己的、没被捕获的变量 | 寄存器（参数从 `r2` 起，`this` 是 `r1`） | 直接作任何指令的操作数，`mov` |
| 被内层函数捕获的变量 | 上下文槽：每个有捕获的作用域层一个上下文，上下文放在寄存器里 | `ld.ctx` / `st.ctx` |
| 脚本顶层的 `var` / 函数 | 全局对象的属性（`DeclareGlobals` 声明） | `ld.global` / `st.global` |
| 脚本顶层的 `let` / `const` / `class` | 脚本上下文（跨脚本共享，不挂在全局对象上） | `ld.ctx` / `st.ctx` |
| 模块变量与导入 | 模块上下文；导入读导出方的格子 | `ld.module` / `st.module` |
| `with` 体内、或可能被宽松模式直接 eval 看到的名字 | 按名字查 | `ld.lookup` / `st.lookup` |

预扫和代码生成用同一份 `Decls`，保证两边的名字解析一致。`for (let …)` 每一轮复制一份上下文，闭包各拿各的那一轮。

暂时性死区（TDZ）：`let` / `const` / `class` 在初始化之前读写要抛 `ReferenceError`。能在编译期证明已经初始化的使用处，
检查直接省掉。

## 指令选择

- 三地址运算直接从寄存器取操作数；小整数用立即数（`li`、`addi`、`jlt.ri`……）；
- 喂给跳转的比较合成一条比较跳转（`jlt`、`jeq.ri`……）；
- 调用先搭窗口：被调函数、receiver、实参放在连续寄存器里（`call`、`call.named`、`call.spread`、`new`）；
- 固有操作走 `call.intr`，运行时函数走 `call.rt`；
- 临时寄存器按栈的次序分配，每个表达式结束就释放（`Emitter::mark` / `release_to`）；
- 跳转偏移是 16 位；前向跳转装不下时，整个单元以长模式重编一遍。

## 异常与 finally

`try` 块在处理表里登记 `[start, end)` 范围与处理位置；抛出时执行器查表，找不到就展开到调用者。
`finally` 用「完成类型 + 值」一对寄存器实现：穿过它的 `return` / `break` / `continue` 先绕进 `finally`，再按记下的
完成类型接着走（`ContinuationToken`）。

## 动态代码

- **间接 eval / `Function`**：当作新脚本编译，跑在全局作用域。
- **直接 eval**：`Compile::compile_direct` 按调用点的**作用域表**编译。调用点能看到的每个绑定都进环境，
  eval 代码接在调用点的环境上跑；宽松模式下 eval 里的 `var` / 函数落进调用它的函数（已有同名绑定就复用，
  否则进一个像 `with` 一样按名字查的 eval 变量对象）；词法冲突报 `SyntaxError`。
- **生成器 / async 函数构造器**：`GeneratorFunction` 等同理，编出对应 `FunctionKind` 的函数。

## 用法

宿主一般不直接调编译器，由执行器自己调用：

```rust,ignore
use j8executor::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};

let unit = j8bytecode::Unit::compile(&Source { text: "1 + 2", file: "a.js" }, CodeKind::Script, DebugInfo::Omit)?;
let (unit, info) = j8bytecode::Unit::compile_module(&source, DebugInfo::Omit)?;   // ES 模块，连同导入 / 导出信息
```

`DebugInfo::Record` 另外为[调试器](debugger.md)记下语句位置和局部变量名（`Code::debug`）；执行器只在接了调试器时才要它。
