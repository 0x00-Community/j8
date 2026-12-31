# Compiler: JS ⇒ bytecode

The compiler of `j8executor` (`src/compiler`) compiles JavaScript to [j8 bytecode](bytecode.md) (`j8bytecode::Unit`), parsing with
[oxc](https://oxc.rs). **Every piece of JS goes through it before running**: scripts, ES modules and dynamic code
(`eval`, `Function`). j8 has no AST interpreter.

```text
source ─ oxc parse + semantic checks ─▶ AST ─ scope resolution ─▶ js/ (destination-driven codegen) ─ Emitter ─▶ Unit
```

## Files

| File | Contents |
|---|---|
| `scope.rs` | which names each scope level declares (`Decls`), which bindings inner functions capture (`Resolver`) |
| `js/mod.rs` | the compiler state, functions and scope levels; `Compile` for `Unit` |
| `js/stmt.rs`, `expr.rs`, `call.rs`, `class.rs`, `func.rs`, `iter.rs`, `pattern.rs`, `names.rs` | statements, expressions, calls, classes, function bodies and generators, iteration, destructuring, name resolution |
| `lazy.rs` | functions put off until they are called |
| `emit.rs` | encoding one function: registers, labels, the constant pool, handlers, positions |
| `completion.rs`, `layout.rs`, `flavor.rs`, `eval.rs` | the completion value, module variable layout, function flavors, direct eval call sites |
| `wasm.rs`, `wasm/` | WebAssembly ⇒ the same instruction set |

Code generation is **destination-driven**: `expr(e, dst)` leaves the value of `e` in `dst`, `value(e)` in a register of
its choice, `effect(e)` nowhere.

## Functions are compiled when they are called

A script is parsed and checked as a whole, and its top level compiled. A function in it, an arrow function or a method as well, is **put off**: the unit has its
name, `length`, kind and place in the text, but no code, and `lazy.rs` keeps what the names around it are bound to
(`Outside`), `this`, `super` and the private names of a class among them. Its first call parses that piece of text again and compiles it, with the functions in it put off in turn. It
keeps its `FuncId`, so closures made before do not notice. Isolates that share a `CodeCache` share what is made.

Compiled at once are functions that would not gain: those of less than 80 bytes, those called where they are written, and
those that take up most of the text (the wrapper of a bundle). So are the constructor and the field initializers of a
class, scripts with a direct `eval`, eval code, and everything while a debugger is attached.

Early errors are still reported when the script is loaded; only the limits of the bytecode (65536 registers or constants)
show when the function is called, as a `SyntaxError`.

## Parsing and early errors

oxc produces the AST and `oxc_semantic` checks it. The **early errors** the spec requires (duplicate declarations,
bad `break` targets, strict-mode restrictions …) are reported here as `SyntaxError`; regex literals are validated at
parse time too. Syntax j8 does not support yet is reported as `Error::Unsupported` with `file:line:column`.

## Where variables live

As in V8, by who can see the variable:

| Variable | Lives in | Bytecode |
|---|---|---|
| a function's own variables nobody captures | registers (parameters from `r2`, `this` is `r1`) | operands of any instruction, `mov` |
| variables inner functions capture | context slots: one context per scope level that has any, the context in a register | `ld.ctx` / `st.ctx` |
| top-level script `var`s / functions | properties of the global object (declared by `DeclareGlobals`) | `ld.global` / `st.global` |
| top-level script `let` / `const` / `class` | the script context (shared across scripts, not on the global object) | `ld.ctx` / `st.ctx` |
| module variables and imports | the module context; imports read the exporter's cell | `ld.module` / `st.module` |
| names inside `with`, or reachable by a sloppy direct eval | looked up by name | `ld.lookup` / `st.lookup` |

The pre-scan and code generation use the same `Decls`, so name resolution agrees. A `for (let …)` copies its context
every iteration, so closures each get their own iteration.

The temporal dead zone: reading or writing a `let` / `const` / `class` before initialization throws a
`ReferenceError`. Uses proven initialized at compile time skip the check.

## Instruction selection

- three-address operations take their operands from registers directly; small integers are immediates (`li`, `addi`,
  `jlt.ri` …);
- a comparison feeding a branch becomes one compare-and-branch (`jlt`, `jeq.ri` …);
- calls build a window: callee, receiver, arguments in consecutive registers (`call`, `call.named`, `call.spread`, `new`);
- intrinsics go through `call.intr`, runtime functions through `call.rt`;
- temporaries are allocated in stack order and released at the end of each expression (`Emitter::mark` /
  `release_to`);
- branches are 16-bit offsets; when a forward branch does not fit, the unit is compiled again in long mode.

## Exceptions and finally

A `try` block registers its `[start, end)` and handler in the handler table; a throw looks it up, and unwinds to the
caller when nothing covers it. `finally` uses a pair of registers, completion kind and value: a `return` / `break` /
`continue` crossing it detours through the `finally` and then carries on as recorded (`ContinuationToken`).

## Dynamic code

- **Indirect eval / `Function`**: compiled as a new script, run in the global scope.
- **Direct eval**: `Compile::compile_direct` compiles against the call site's **scope table**. Every binding visible at
  the call site goes into the environment and the eval code runs chained onto the call site's environment; sloppy
  `var`s / functions in eval land in the calling function (reusing a binding of the same name, otherwise going into an
  eval variable object looked up like `with`); lexical conflicts raise `SyntaxError`.
- **Generator / async function constructors**: `GeneratorFunction` and friends compile a function of that
  `FunctionKind`.

## Use

Hosts rarely call the compiler; the executor does:

```rust,ignore
use j8executor::{Compile, DebugInfo};
use j8framework::{CodeKind, Source};

let unit = j8bytecode::Unit::compile(&Source { text: "1 + 2", file: "a.js" }, CodeKind::Script, DebugInfo::Omit)?;
let (unit, info) = j8bytecode::Unit::compile_module(&source, DebugInfo::Omit)?;   // an ES module, with its imports / exports
```

`DebugInfo::Record` also keeps statement positions and local variable names for a [debugger](debugger.md)
(`Code::debug`); the executor asks for it only when a debugger is attached.
