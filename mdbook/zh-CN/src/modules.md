# 模块

## 文件里的 ES 模块

`rt.eval_module(text, file)` 把 `text` 当 ES 模块跑。`DefaultPlatform` 按引用方的文件解析 `import`（规范化路径，不处理
`node_modules`）。别的规则（包、URL、虚拟文件系统）就自己写 `Platform::load_module`。

`load_module` 拿到引用方模块的名字（`referrer`）和说明符，返回模块的规范化名字和源码，或者要抛出的错误。静态 `import`
失败时，引用它的模块就以这个错误失败；`import()` 以它拒绝，原样不变。`Scope::module_not_found(referrer, specifier)` 给出
常用的那个错误：`TypeError` "Cannot find module '…' imported from '…'"，默认实现抛的也是它。

`eval_module` 返回这个模块求值的 promise。没有顶层 `await` 时，`eval_module` 返回时它已经兑现；有顶层 `await` 时，
由 `run_until_idle` 推进等待中的模块，整张模块图跑完它才落定。模块在第一次挂起前抛出的错误，`eval_module` 仍然直接返回错误。

执行器侧：加载、链接是同步的；求值按规范的循环模块记录来做，用了顶层 `await` 的模块当作 async 函数跑，导入它的模块等它
跑完再跑。import 绑定实时读导出方的槽；`ResolveExport` 处理间接导出、`export *`、歧义；支持命名空间对象、动态
`import()`、`import.meta`。

## Rust 写的原生模块：`#[j8::module]`

```rust,ignore
#[j8::module("myhost:kv", "kv")]
impl Kv {
    fn get(key: &str) -> Option<String> { /* … */ }
}

j8::runtime! { pub MyHost { modules: [Kv], } }
```

`import kv, { get } from "myhost:kv"` 经 `HostPlatform` 工作。序言可以用 `native["myhost:kv"]` 拿到同一个对象，
比如用来实现 `require`。

原生模块没有源码文本。`HostPlatform` 用 `ModuleLoad::Host { path, exports }` 应答导入；执行器给每个导出名声明一个绑定，
再向 `Platform::host_module(scope, path, name)` 要每个值，然后把模块标成已求值。值在 Rust 里读出，脚本拿到的只有导出，
没有任何通向注册表的东西。

## 自定义平台

dune 的 `node:` 模块是序言建的 JavaScript 对象，不是 Rust 类型。它用自己的平台把它们作为宿主模块供给 `import`：
`load_module_with_cache` 报出导出名，`host_module` 在 Rust 里从注册表读出每个值；别的说明符交给里面那层平台。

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
            Ok(b) => b.export(scope, Glue::natives(scope), name), // 在 Rust 里从注册表读
            Err(()) => self.inner.host_module(scope, path, name),
        }
    }
    fn now(&self) -> Duration { self.inner.now() }
    fn wall_clock(&self) -> Duration { self.inner.wall_clock() }
    fn print(&self, line: &str) { self.inner.print(line); }
}

impl<P: Pool> Pool for NodePlatform<P> {               // Platform 要求 Pool：也转发
    fn threads(&self) -> usize { self.inner.threads() }
    fn run(&self, jobs: Vec<Task<'_>>) { self.inner.run(jobs); }
}
```

返回值的第一个元素是模块的规范名，模块按它缓存：第二次解析到同一个名字的 `import` 拿到同一个模块。解析成 `None` 的说明符让
import 失败，报 `Error::Syntax("… Cannot find module '…'")`。

## CommonJS

j8 本身不知道 CommonJS。dune 的 `require`、`module`、`node_modules` 与 `package.json`（`main` / `exports` / `imports`）解析
都是序言里的 JavaScript（`dune/src/node/loader.js`），ESM 侧的裸说明符解析在 `dune/src/node/esm.rs`。见 [dune](dune.md)。

## `import.meta`

模块第一次用到 `import.meta` 时才建。引擎拿一个没有原型的对象调用 `Platform::import_meta(scope, path, meta)`；默认只写 `url`，值是模块的路径。
宿主要给更多东西（比如浏览器的 `resolve`）就自己写这些属性。返回的错误由 `import.meta` 抛出，下次用到时会再问宿主。

## 导入属性

`import data from "./a.json" with { type: "json" }` 和 `import("./a.json", { with: { type: "json" } })` 向宿主要一个带类型的模块。
引擎读出属性，调用 `Platform::load_typed_module(scope, referrer, specifier, module_type, cached)`；有哪些类型由宿主决定，默认一个也没有
（抛 `TypeError`）。`DefaultPlatform` 支持 `json` 和 `text`。

宿主应答 `ModuleLoad::Json { path, text }` 或 `ModuleLoad::Text { path, text }`，模块由引擎建：唯一的导出 `default` 是解析出的值
（解析不了就是 `SyntaxError`）或者文本本身。同一个文件可以同时是源码、JSON 和文本模块，各建一次；`cached(path)` 告诉宿主这个 realm 里有没有它。宿主自己的类型用
`ModuleLoad::Host` 应答，路径里要写明类型。

属性只有 `type` 一个；别的属性在 import 声明里是 `SyntaxError`，在 `import()` 里是 `TypeError`。
`Scope::parse_json` 是给宿主用的 `JSON.parse`。
