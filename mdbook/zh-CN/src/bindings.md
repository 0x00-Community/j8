# 绑定宏

宏在 `crates/j8macros`（j8macros），经门面 crate 写成 `#[j8::class]` 等；运行时支撑在 `crates/j8binding`，对应 V8 的
`FunctionTemplate` / `ObjectTemplate`。三个宏各一个文件（`class.rs` / `object.rs` / `function.rs`），读 `#[js(…)]`、
分析签名、生成转换包装的共用代码在 `method.rs`。
迭代器与异步双向交互的完整示例见[用宏开发自定义内容](custom-host.md)。

## `#[j8::class]`：Rust 类型导出为 JS 类

放在 `impl` 块上：为每个方法生成转换包装（`fn(scope, this, args) -> Result<Value>`）并实现 `j8::Class`。实例是宿主对象（`ObjectKind::Host`）：
Rust 值放在 JS 对象里、在 GC 堆中，所以类型要派生 `j8::Trace`，回收器才看得到它持有的每个 JS 值。

```rust,ignore
#[derive(j8::Trace)]
struct Counter { n: f64 }

#[j8::class]                      // 或 #[j8::class("name")]；缺省是类型名
impl Counter {
    #[js(constructor)]            // `new Counter(…)`；直接调用抛 TypeError
    fn new(start: Option<f64>) -> Self { Self { n: start.unwrap_or(0.0) } }

    fn inc(&mut self, by: f64) -> f64 { self.n += by; self.n }   // 原型方法，名字转 camelCase

    #[js(getter)]
    fn value(&self) -> f64 { self.n }

    #[js(setter, name = "value")]
    fn set_value(&mut self, v: f64) { self.n = v }

    fn zero() -> f64 { 0.0 }      // 没有 self：构造器上的静态方法
}

let handle = Counter::install(&mut scope, global);      // 全局 `Counter`，返回构造器与原型
let obj = handle.instance(&scope, Counter { n: 1.0 });   // 从 Rust 建实例
```

### 继承：`#[j8::class(extends = Base)]`

```rust,ignore
#[derive(j8::Trace)]
struct Dog { base: Animal, tricks: u32 }

impl AsRef<Animal> for Dog { fn as_ref(&self) -> &Animal { &self.base } }
impl AsMut<Animal> for Dog { fn as_mut(&mut self) -> &mut Animal { &mut self.base } }

#[j8::class(extends = Animal)]
impl Dog { … }
```

`Dog.prototype` 的原型是 `Animal.prototype`，`Dog` 的原型是 `Animal`（还没装的话先装到同一目标上），所以 `instanceof`
成立，`Animal` 的方法经 `AsRef` / `AsMut` 在 `Dog` 上跑。链多长都行。

## `#[j8::object]`：只有关联函数的 `impl` 导出为普通对象

```rust,ignore
struct Fs;

#[j8::object("fs")]
impl Fs {
    fn exists_sync(path: &str) -> bool { … }        // fs.existsSync
    #[js(getter)]
    fn sep() -> String { "/".into() }               // fs.sep（访问器）
}
```

## `#[j8::function]`：导出一个函数

```rust,ignore
#[j8::function]                    // 或 #[j8::function("name")]
fn greet(name: &str) -> String { format!("hi {name}") }

greet::install(&mut scope, global);   // 原函数保留，旁边生成同名模块，`greet::NATIVE` 是宿主函数
```

## `#[j8::module]`：原生模块

和 `#[j8::object]` 一样，但应答一个或多个模块说明符（第一个是规范名）。在 `j8::runtime!` 声明的运行时里，它供给
`import`（一个缺省导出加每个成员一个具名导出），并放进隐藏注册表（序言里是 `native["node:fs"]`），供序言的 `require` 使用；导入在 Rust 里绑定，没有源码文本。

```rust,ignore
#[j8::module("node:fs", "fs")]
impl Fs {
    fn exists_sync(path: &str) -> bool { … }
}
```

```js
import fs, { existsSync } from "node:fs";
```

## 属性

| 属性 | 含义 |
|---|---|
| `#[js(constructor)]` | 构造器（返回 `Self` 或 `Result<Self, Error>`）；没有它，这个类不能 `new` |
| `#[js(getter)]` / `#[js(setter)]` | 访问器；同名的 getter 与 setter 组成一对 |
| `#[js(static)]` | 静态方法（没有 `self` 的方法缺省就是） |
| `#[js(name = "…")]` | JS 里的名字 |
| `#[js(skip)]` | 不导出 |
| `#[js(enumerable)]` | 用在 `#[j8::object]` 的成员上：做成可枚举的自有属性，`Object.keys`、`{ ...o }`、`Object.assign` 都能拿到（`#[j8::object("name", enumerable)]` 让所有成员都这样，和 V8 的 `ObjectTemplate` 一致） |

## 参数与返回值

参数按**类型**取：

| 参数类型 | 拿到什么 |
|---|---|
| `&mut Scope<'_, '_>` | 当前 agent（不算 JS 实参，放在哪个位置都行） |
| `This` | 原始的 `this` |
| `Rest` | 剩下的全部实参 |
| `&str` | ToString 后借用 |
| 其他 | 依次用 `FromJs` 转换：`f64` / `i32` / `u32` / `usize` / `bool` / `String` / `JsString` / `JsObject` / `Value` / `Option<T>` / `Vec<T>` |

返回值用 `IntoJs` 转换；`Result<T, Error>` 在 `Err` 时抛出。参数里的生命周期写成 `'scope`。

句柄类型：

| 类型 | 作参数 | 作返回值 |
|---|---|---|
| `Value<'scope>` / `JsObject<'scope>` | 任意 JS 值；作为 class 的字段是被追踪的边 | 值本身 |
| `j8::Function<'scope>` | 可调用的值（不可调用抛 `TypeError`）；`.call(a, this, args)`；作为字段是被追踪的边 | 这个函数 |
| `ScopeGlobal<'p, ValueBrand>` | 根：给堆外的代码（线程、通道、Rust 结构体）留住一个 JS 值；`a.local(&g)` 读 | `&ScopeGlobal` 把值还回去 |
| `j8::Bytes` | `ArrayBuffer` / TypedArray / `DataView` 的字节 | 新 `Uint8Array` |
| `j8::Promise<T>` | JS promise（像 `await` 那样接收），在 Rust 里 `.await` | — |
| `j8::Json<T>`（feature `json`） | 任何 `serde::Deserialize` 类型，经 `JSON.stringify` 读 | 任何 `serde::Serialize` 类型，经 `JSON.parse` 造 |

## 抛异常

拿 `&mut Scope`、返回 `Result<T, Error>`，用 `a.throw(kind, message)` 造错误：

```rust,ignore
fn must(a: &mut Scope<'_, '_>, name: &str) -> Result<String, Error> {
    std::env::var(name).map_err(|_| a.throw(ErrorKind::Type, &format!("{name} is not set")))
}
```

错误要晚些才知道、或者想要结构化的错误（Node 的 `err.code`）时，返回一个自己的类型，让它的 `IntoJs` 去抛。dune 的
`host.rs` 用 `Io<T>` 这样做：

```rust,ignore
pub struct Io<T>(pub Result<T, Failure>);

impl<'scope, T: IntoJs<'scope>> IntoJs<'scope> for Io<T> {
    fn into_js(self, a: &mut Scope<'scope, '_>) -> Result<Value<'scope>, Error> {
        match self.0 {
            Ok(v) => v.into_js(a),
            Err(f) => Err(a.throw(f.kind, &f.message)),   // "ENOENT: no such file or directory, open 'a.txt'"
        }
    }
}
```

序言再从消息开头读出 code、设到 `err.code` 上。因为 `IntoJs` 在运行时线程上跑，这对 `async fn` 的结果也适用。

## 绑定类型的要求

- `#[j8::class]` 类型存在 JS 对象里、在 GC 堆中：它是 `Send + Sync`，派生 `j8::Trace`，可以带 `'scope` 生命周期
  （`struct Hooks<'scope>`、`impl<'scope> Hooks<'scope>`）。它的 JS 值是字段（`Value<'scope>`、`j8::Function<'scope>` …），
  回收器追踪它们、随对象一起搬。既不是 JS 值、也没有实现 `Trace` 的字段（`Arc`、连接）标 `#[collect(require_static)]`。
  和线程共享的状态用 `Arc` / 原子量（见 `dune/src/web/timer.rs` 的 `Timer`）。
- 方法回调 JS、JS 又碰到同一个对象（已借用时再要 `&mut self`）会抛 `TypeError`，不会 panic。
- class 的 JS 字段是边、不是根，所以经由宿主对象形成的环（回调捕获了持有它的对象）和别的垃圾一样被回收。`ScopeGlobal`
  是根：只放在堆外，⛔ 放进 class 的字段。
- 宿主对象和它的 JS 包装是同一个对象：它活着的时候，从任何路径拿到的都是同一个 JS 对象。
- class 的 `Drop` 不能读它的 JS 字段：`Drop` 运行时它们可能已经不在了。
- 生命周期：`'scope` 是堆里值唯一的生命周期；不持有 JS 值的 class 不需要生命周期。

```rust,ignore
#[derive(Default, j8::Trace)]
struct Hooks<'scope> {
    on: Option<j8::Function<'scope>>,
    kept: Option<Value<'scope>>,
}

#[j8::class]
impl<'scope> Hooks<'scope> {
    #[js(constructor)]
    fn new() -> Self { Self::default() }

    fn set(&mut self, f: j8::Function<'scope>, keep: Value<'scope>) { self.on = Some(f); self.kept = Some(keep); }

    fn fire(&self, a: &mut Scope<'scope, '_>, x: f64) -> Result<Value<'scope>, Error> {
        match self.on {
            Some(f) => f.call(a, Value::Undefined, &[x.into(), self.kept.unwrap_or(Value::Undefined)]),
            None => Ok(Value::Undefined),
        }
    }
}
```
