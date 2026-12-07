# 为 j8 做贡献

[🇺🇸 English](CONTRIBUTING.md) · **🇨🇳 简体中文**

## 提交信息

j8 使用 [Conventional Commits](https://www.conventionalcommits.org/zh-hans/)：

```
<type>(<scope>): <summary>

<正文：原来哪里错了或缺了什么，这次改动为什么能解决>

Fixes #123
```

- **summary**：祈使语气、小写开头、结尾不加句号，不超过 72 个字符。
- **正文**：小改动可省略；每行不超过 72 列。
- **脚注**：解决的 issue 写 `Fixes #N` / `Closes #N`，相关但不解决的写 `Refs #N`。
- 公开 API 的破坏性改动在 scope 后加 `!`（`feat(executor)!: ...`），并加 `BREAKING CHANGE:` 脚注。

### 类型

| type | 用途 | PR 标签 |
|---|---|---|
| `feat` | 新功能或新 API | `enhancement` |
| `fix` | 修 bug、修规范偏差、修崩溃 | `bug` |
| `perf` | 更快或更省，行为不变 | `perf` |
| `refactor` | 重构，行为不变 | `enhancement` |
| `test` | 只改测试和基线（`tests/*.passing`） | — |
| `docs` | README、book（`mdbook/`）、`EMBEDDING.md` | `documentation` |
| `build` / `ci` | Cargo 清单、依赖、workflow | — |
| `chore` | 发版及其他 | — |

### Scope

scope 写改动所在的部分，去掉 `j8` 前缀：

`binding` `builtins` `bytecode` `compiler` `executor` `framework` `jit` `lockfree` `napi` `platform` `taskqueue` `macros`

或其中的某个功能：`atomics` `buffer` `typed` `eval` `module` `shape` `json` `regexp` `gc` `wasm` `intl` `debugger` `test262` `release` `mdbook`。

示例：

```
fix(atomics): wait and notify on shared backing queues
perf(module): store module table in GcCell to avoid O(N^2) cloning
feat(napi): implement node_api_create_external_string_{latin1,utf16}
test(test262): run synchronous Atomics tests across real agents
chore(release): prepare j8 0.6.2
```

## 分支与 PR

- 从 `main` 拉分支，命名 `<type>/<简短主题>`（`fix/eval-caller`、`perf/module-load-cache`）。
- 一个 PR 只做一件事；PR 标题遵循上面的提交格式。
- PR 描述里用 `Fixes #N` 关联 issue，合并时自动关闭，并显示在 *Development* 栏。
- PR 按上表打一个标签。
- 每个提交都应能单独编译通过。

## 开 PR 之前

```sh
cargo check --workspace
cargo test --release --test test262          # 不得低于 tests/test262.passing
J8_TEST262_JIT=1 cargo test --release --test test262
cargo test --release --test wasmspec         # 改了 wasm 时
cargo test --release --test wasmjsapi        # 改了 WebAssembly JS API 时
```

test262、wasmspec、wasmjsapi 的基线只许增长。改动让更多用例通过时，用 `J8_TEST262_UPDATE=1` 等更新基线，放在单独的 `test(...)` 提交里。

## 代码约定

- 模块私有 `mod`，用平铺的 `pub use` 导出；禁止 `pub mod`。
- 禁止 `static` / `'static`（枚举里的 `&'static str` 除外）。
- 字符串反序列化后立即转成枚举；转换走 `From` / `TryFrom`。
- 源文件不写注释；文档放在 README 和 book 里。

## Issue

请使用 issue 模板。bug 报告需要给出能复现的最小 JS（或 Rust 嵌入代码）、j8 的行为，以及规范或 V8 的行为。
