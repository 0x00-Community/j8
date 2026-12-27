# Building a host

This part shows how to build your own JavaScript runtime on the `j8` crate, the way [dune](dune.md) and
[workerd](workerd.md) are built. The macros attribute by attribute: [Binding macros](bindings.md).

## Setup

```toml
[dependencies]
j8 = "0.4"                                          # default feature `runtime`: executor + built-ins + platform
# j8 = { version = "0.4", features = ["jit"] }      # + the JIT (x86-64 Unix and Windows, AArch64 Linux)
# j8 = { version = "0.4", features = ["json"] }     # + j8::Json<T> (serde)
```

| Path | What it is |
|---|---|
| `#[j8::object]` / `#[j8::class]` / `#[j8::function]` / `#[j8::module]` | bind Rust to JS |
| `j8::runtime!` | declare a runtime: which bound types go where, plus a JS prelude |
| `j8::Runtime` | a ready execution environment: `eval`, `eval_module`, `run_until_idle`, `set`, `text`, `enter` |
| `j8::Host` / `j8::HostPlatform` | the trait `runtime!` implements / the platform serving its native modules (stateless: runtimes may share one) |
| `j8::frame` | `j8framework`: `Scope`, `Error`, `ErrorKind`, `Value`, `Platform`, `Source` … |
| `j8::platform::DefaultPlatform` | the standard-library platform |
| `j8::executor::Executor` | the bytecode executor; `with_tier` adds the JIT |
| `j8::Promise<T>` | a JS promise awaited from Rust |
| `j8::Glue` | `Glue::spawn` / `Glue::settle`: hand-made promises |
| `j8::Glue::natives` / `Glue::seal` | the realm's hidden registry (no global leads to it) / freeze it once installed |

## The smallest host

```rust,ignore
use std::num::NonZeroUsize;
use std::process::ExitCode;

use j8::executor::Executor;
use j8::frame::{Scope, Error, ErrorKind};
use j8::platform::DefaultPlatform;

/// Machine access, kept in the registry as `env`
struct Env;

#[j8::object("env")]
impl Env {
    fn var(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    /// Throws a TypeError when the variable is missing
    fn must(a: &mut Scope<'_, '_>, name: &str) -> Result<String, Error> {
        std::env::var(name).map_err(|_| a.throw(ErrorKind::Type, &format!("{name} is not set")))
    }
}

/// The public API is JavaScript, built on the natives
const PRELUDE: &str = r#"
(function (native) {
  'use strict';
  globalThis.home = () => native.env.var('HOME');
})
"#;

j8::runtime! {
    pub Hello {
        natives: [Env],
        prelude: PRELUDE,
    }
}

fn main() -> ExitCode {
    let platform = Hello::platform(DefaultPlatform::default());
    // One loop thread is enough for one runtime; give more for many
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = match Hello::runtime(set, Executor::default()) {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("prelude failed: {e}");
                return ExitCode::FAILURE;
            }
        };
        match rt.eval("home()", "main.js").and_then(|g| rt.run_until_idle().map(|()| g)) {
            Ok(g) => {
                println!("{}", rt.text(&g));
                ExitCode::SUCCESS
            }
            Err(Error::Exception) => {
                eprintln!("Uncaught {}", rt.exception_text());
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        }
    })
}
```

The steps are always the same:

1. `X::platform(inner)` wraps a platform in a `HostPlatform` for runtime `X`. Keep it alive as long as the runtime:
   `Runtime<'p>` borrows it.
2. `j8::EventLoopSet::scope(&platform, threads, |set| …)` starts the loop threads the runtimes live on, for the length of
   the closure.
3. `X::runtime(set, executor)` creates the isolate and the context on the least loaded loop thread, installs everything
   and runs the preludes. A prelude that throws comes back as `Err` here. Every later call (`eval`, `enter`,
   `run_until_idle`) is a message to that thread and waits for its answer; any host thread may make it.
4. `rt.eval(text, file)` runs a script and returns a `ScopeGlobal<'p, ValueBrand>` (a root that outlives the
   call); `rt.text(&g)` turns it into a string with ToString.
5. `rt.run_until_idle()` waits until no async host work is left. Call it after every `eval` if your bindings have
   `async fn`s or return promises; otherwise those promises never settle.

## The split: Rust bindings + a JS prelude

Both samples split the work the same way:

- **Rust** does only what needs the machine (files, sockets, clocks, processes), small and flat.
- **JavaScript** (the prelude) builds the real API on top: classes, argument checking, Node / Web semantics. Much less
  code than doing it all through bindings.

`runtime!` has four sections, all optional, in this order, each followed by a comma:

| Section | Takes | Ends up at |
|---|---|---|
| `globals: [..]` | `#[j8::class]` / `#[j8::object]` types | the global object: `globalThis.Process` |
| `modules: [..]` | `#[j8::module("node:x", "x")]` types | `import … from "node:x"` and `native["node:x"]` in the prelude |
| `natives: [..]` | `#[j8::class]` / `#[j8::object]` types | the hidden registry the prelude receives: `native.env`, `native.KvStore` |
| `prelude: EXPR` | JavaScript (a `&'static str`) | evaluated once after everything is installed: a function expression, called with the registry |

The JS name is the macro argument (`#[j8::object("env")]` ⇒ `env`), else the Rust type name. Methods are renamed to
camelCase (`exists_sync` ⇒ `existsSync`) unless `#[js(name = "…")]` says otherwise.

The registry lives in the realm's host slot, not on the global object: no property, prototype or binding leads to it,
so `eval`, `import()` and walks from `globalThis` cannot find it. A prelude is a function expression (not a call), and
j8 calls it with the registry:

```js
(function (native) {
  'use strict';
  const { clock, Timer } = native;        // natives bound in Rust
  globalThis.setTimeout = (f, ms) => { /* … */ };
  native.runMain = (file) => { /* … */ }; // entry points the host calls
})
```

What the prelude keeps from the registry is only as private as the prelude keeps it: do not store it where user code
can read it, and do not call it through methods user code can replace (`Function.prototype.call`,
`Array.prototype.map` …). When everything is installed, `Glue::seal(a, Glue::natives(a))` gives the registry and the
plain objects in it a null prototype and freezes them. A host whose glue is an ES module boots it with
`rt.boot_module(text, file)` (`ScriptKind::Entry`): evaluated synchronously, its default export is called with the
registry, and a rejected result is the boot's error. An entry module has no static imports and a private record: no
specifier resolves to it, and a module script loaded at the same path first is never used for it.

A long prelude can be split into files joined with `concat!(include_str!("a.js"), include_str!("b.js"))`, as
`dune/src/node/mod.rs` does.

### Passing data in: `Runtime::set`

`rt.set("a.b.c", value)` defines `c` on `globalThis.a.b`, converting `value` with `IntoJs`. Numbers, strings, `Vec<T>`,
`BTreeMap<String, T>`, `Option<T>` all work:

```rust,ignore
rt.set("process.argv", args)?;                                        // Vec<String> ⇒ array
rt.set("process.env", std::env::vars().collect::<BTreeMap<_, _>>())?; // map ⇒ object
```

The parent object must exist already (the prelude makes it). That is how dune sets `process.argv` and friends without
the prelude knowing about Rust.

### Calling into the prelude

Put a function on the registry and call it with `rt.call_native`; the argument is converted with `IntoJs`:

```rust,ignore
rt.call_native("runMain", file.to_owned())?;
rt.run_until_idle()?;
```

For lower-level work, `rt.enter(|a| …)` gives you the context's `Scope` (`a.get_named`, `a.call`, `a.local`,
`a.to_string` …). `Value`s can't leave the closure; root them with `a.global(v)` (a
`ScopeGlobal<'p, ValueBrand>`) for later.

## What an Error means

| Variant | Meaning | What hosts do |
|---|---|---|
| `Error::Exception` | JS threw; the value waits in the isolate's pending slot, as in V8 | `rt.exception_text()` ⇒ `Uncaught …` with the stack |
| `Error::Syntax(msg)` | the source doesn't parse | print `msg` |
| `Error::Unsupported(msg)` | syntax j8 doesn't support yet | print `msg` |

## Stack traces

Every error object gets a V8-style `stack` (`new Error()`, errors the engine throws, and `a.throw` in a binding,
whose top frame is the JS call of the binding):

```text
Error: boom
    at inner (main.js:2:10)
    at new Box (main.js:6:14)
    at main.js:9:1
```

- `stack` is an accessor on `Error.prototype`, as in the TC39 proposal (V8 puts one on each error): made when read, from
  the error's `name` and `message` at that time; assigning a string puts an own `stack` in front of it. `Error.stackTraceLimit` (10, read from `Error` itself) caps the frames; `Error.captureStackTrace(obj)` puts one on
  any object.
- An error keeps only its frames (code, bytecode offset, whether it constructs); names, scripts, lines and columns are
  looked up when `stack` is read, so errors nobody reads cost no formatting.
- `a.stack_trace(limit)` gives the running JS frames, innermost first, as `CallSite { function, script, line, column,
  constructor }` (1-based, columns in UTF-16 units; `Display` prints the frame as `stack` does). `a.stack_text(v)` is a
  thrown value's `stack`, or its ToString without one; `Runtime::exception_text` uses it.
- Positions come from a table the compiler writes next to the bytecode (`Code::positions`, instruction index
  ⇒ byte offset in the source), marked at statements, calls, `new` and property loads, as V8 does. Compiling works out
  no line or column: each loaded script keeps its source text next to its code (one `Arc<str>`, freed with the
  script's functions), and the first time a position in it is asked for, its line starts are indexed with a checkpoint
  every 4 KB. A lookup is then a binary search and at most 4 KB of counting, also in a minified script on one line.
  The cost is the source text kept in memory, as V8 keeps it.
- Not shown yet: built-in frames, receiver type names (`Object.method`), async frames, `captureStackTrace`'s frame to
  hide. With the JIT on, a function running as compiled code can be missing or point at the line it was entered on.

## Building on another runtime

```rust,ignore
j8::runtime! { pub Web  { natives: [Stdio, Clock, Codec, Random, Timer, Http], prelude: WEB_PRELUDE, } }
j8::runtime! { pub Dune: Web { globals: [Process], natives: [Fs, Os, Child], prelude: NODE_PRELUDE, } }
```

`Dune` installs everything `Web` does first, then its own types, and runs `Web`'s prelude before its own. Module lookups
try the child's modules first, then the parent's. The parent doesn't change, so a third party can extend `Dune` without
forking it.

## The JIT

```rust,ignore
let executor = Executor::default().with_tier(j8::jit::Jit::default());
let rt = MyHost::runtime(set, executor)?;
```

## Structured clone

**Cloning a value** to another realm, runtime or thread (structured clone: `postMessage`, workers, `structuredClone`):

```rust,ignore
let packed = j8::serialize_value(a, value, &transfer, &mut j8::Plain)?;     // bytes, shared memories, moved buffers. Send
let copy = j8::deserialize_value(b, packed, &mut j8::Plain)?;              // there: a value of the running realm
```

- Primitives and BigInt, wrapper objects, `Date`, `RegExp`, arrays with holes and own properties, objects, `Map`, `Set`,
  errors (name, message, stack, cause), `ArrayBuffer` (resizable too), `SharedArrayBuffer`, typed arrays and `DataView`.
  An object is written once and referenced after, so cycles and views over one buffer stay together.
- `transfer` lists `ArrayBuffer`s to move; they are detached only once the whole value is written. A `SharedArrayBuffer`
  crosses as its memory, so both sides see the same bytes.
- A refusal is `CloneError::DataClone(text)` with V8's texts; a getter that throws gives `CloneError::Thrown`. The reader
  checks every length, index and view bound: malformed bytes are a `CloneError`, not a panic.
- **Platform objects** go through a `Delegate` (`is_host_object`, `write_host_object`, `read_host_object`; `Plain` refuses
  them), which writes and reads with `Serializer` / `Deserializer` (`write_varint`, `write_bytes`, `write_value`, …). The
  serializer holds object pointers for the whole call, so a delegate that calls into JavaScript uses `Scope::call`, never
  `call_safe` or `get_named_safe`: those may let a moving collection run in the middle of it.
- The tags are V8 `ValueSerializer`'s, but the header carries a version of its own: the bytes are not meant for V8.

## Where to look in the samples

| You want to … | Look at |
|---|---|
| set up a runtime, run a file, report errors, exit codes | `dune/src/cli/`, `dune/src/session.rs` |
| a REPL (several `eval`s sharing one global object) | `dune/src/repl.rs` |
| Node-style errors with codes; blocking work off-thread | `dune/src/host.rs` |
| bind plain objects (`stdio`, `clock`, `codec`, `random`) | `dune/src/web/mod.rs` |
| a cancellable promise (`Glue::spawn`) | `dune/src/web/timer.rs` |
| an async file system | `dune/src/node/fs.rs` + `fs.js` |
| a custom `Platform` for JS-written modules; `Runtime::set` | `dune/src/node/mod.rs` |
| a module loader in JS (`require`, `node_modules`, `package.json`) | `dune/src/node/loader.js` |
| a class with Rust state, used only by the prelude | `samples/workerd/src/main.rs` (`KvStore`) + `prelude.js` |
| call a JS-defined entry point per request | `samples/workerd/src/main.rs` (`Worker`) |
