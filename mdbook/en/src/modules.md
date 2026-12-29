# Modules

## ES modules from files

`rt.eval_module(text, file)` runs `text` as an ES module. `DefaultPlatform` resolves `import` relative to the importing
file (canonical paths, no `node_modules`). For other rules (packages, URLs, a virtual file system), write your own
`Platform::load_module`.

`load_module` gets the importing module's name (`referrer`) and the specifier, and returns the module's normalized
name and source, or the error to throw. A static `import` that fails makes the importing module fail with that error,
and `import()` rejects with it, unchanged. `Scope::module_not_found(referrer, specifier)` makes the usual one, a
`TypeError` "Cannot find module '…' imported from '…'", which is also what the default implementation throws.

`eval_module` returns the promise for the module's evaluation. Without top-level `await` it is already fulfilled when
`eval_module` returns; with it, `run_until_idle` drives the awaiting modules and the promise settles when the whole
graph has finished. A module that throws before it first suspends still makes `eval_module` return an error.

On the executor's side, loading and linking are synchronous; evaluation follows the spec's cyclic module records, so a
module that uses top-level `await` runs as an async function and the modules that import it wait for it. Import
bindings read the exporter's slots live; `ResolveExport` handles indirect exports, `export *` and ambiguity; namespace
objects, dynamic `import()` and `import.meta` are supported.

## Native modules in Rust: `#[j8::module]`

```rust,ignore
#[j8::module("myhost:kv", "kv")]
impl Kv {
    fn get(key: &str) -> Option<String> { /* … */ }
}

j8::runtime! { pub MyHost { modules: [Kv], } }
```

`import kv, { get } from "myhost:kv"` works through `HostPlatform`. A prelude reaches the same object as
`native["myhost:kv"]`, for example to implement `require`.

A native module has no source text. `HostPlatform` answers the import with `ModuleLoad::Host { path, exports }`; the
executor declares one binding per export, asks `Platform::host_module(scope, path, name)` for each value and marks the
module evaluated. The values are read in Rust, so script gets the exports and nothing that leads to the registry.

## A custom platform

dune's `node:` modules are JavaScript objects built by the prelude, not Rust types. dune serves them to `import` as
host modules from a platform of its own: `load_module_with_cache` names the exports, `host_module` reads each value
from the registry in Rust, and every other specifier goes to the inner platform.

```rust,ignore
impl<P: Platform> Platform for NodePlatform<P> {
    fn load_module_with_cache(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str, cached: &ModuleLookup<'_>) -> Result<ModuleLoad, Error> {
        match Builtin::try_from(specifier) {
            Ok(b) => Ok(ModuleLoad::Host { path: format!("node:{}", b.spec().0), exports: b.export_names() }),
            Err(()) => self.inner.load_module_with_cache(scope, referrer, specifier, cached),
        }
    }
    fn host_module<'s>(&self, scope: &mut Scope<'s, '_>, path: &str, name: &str) -> Result<Value<'s>, Error> {
        match Builtin::try_from(path) {
            Ok(b) => b.export(scope, Glue::natives(scope), name), // read from the registry in Rust
            Err(()) => self.inner.host_module(scope, path, name),
        }
    }
    fn now(&self) -> Duration { self.inner.now() }
    fn wall_clock(&self) -> Duration { self.inner.wall_clock() }
    fn print(&self, line: &str) { self.inner.print(line); }
}

impl<P: Pool> Pool for NodePlatform<P> {               // Platform requires Pool: forward it too
    fn threads(&self) -> usize { self.inner.threads() }
    fn run(&self, jobs: Vec<Task<'_>>) { self.inner.run(jobs); }
}
```

The first element of the pair is the module's normalized name, and modules are cached by it: a second `import` that
resolves to the same name gets the same module. A specifier that resolves to `None` fails the import with
`Error::Syntax("… Cannot find module '…'")`.

## CommonJS

j8 itself doesn't know CommonJS. dune's `require`, `module`, and `node_modules` / `package.json` resolution (`main` /
`exports` / `imports`) are JavaScript in the prelude (`dune/src/node/loader.js`); bare specifiers on the ESM side are
resolved in `dune/src/node/esm.rs`. See [dune](dune.md).

## `import.meta`

`import.meta` is made when a module first asks for it. The engine calls `Platform::import_meta(scope, path, meta)` with an
object that has no prototype; by default it gets `url`, the path of the module. A host that has more to say (a browser's
`resolve`) writes the properties itself. An error is what `import.meta` throws, and the host is asked again the next time.

## Import attributes

`import data from "./a.json" with { type: "json" }` and `import("./a.json", { with: { type: "json" } })` ask the host
for a module of a type. The engine reads the attributes and calls `Platform::load_typed_module(scope, referrer,
specifier, module_type, cached)`; which types there are is the host's decision, and by default there are none (a `TypeError`).
`DefaultPlatform` loads `json` and `text`.

A host answers with `ModuleLoad::Json { path, text }` or `ModuleLoad::Text { path, text }`, and the engine makes the
module: its one export, `default`, is the parsed value (a `SyntaxError` if it does not parse) or the text. One file can
be a source, a JSON and a text module at once; each is made once, and `cached(path)` tells whether the realm has it. For a type of its own a host answers with
`ModuleLoad::Host` and a path that names the type.

`type` is the only attribute; another one is a `SyntaxError` in an import declaration and a `TypeError` from `import()`.
`Scope::parse_json` is `JSON.parse` for hosts.
