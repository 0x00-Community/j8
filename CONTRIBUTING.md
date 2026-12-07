# Contributing to j8

**🇺🇸 English** · [🇨🇳 简体中文](CONTRIBUTING.zh-CN.md)

## Commit messages

j8 uses [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>(<scope>): <summary>

<body: what was wrong or missing, and why this change fixes it>

Fixes #123
```

- **summary**: imperative, lower case, no trailing period, at most 72 characters.
- **body**: optional for small changes; wrap at 72 columns.
- **footer**: `Fixes #N` / `Closes #N` for the issue the commit resolves, `Refs #N` for a related one.
- A breaking change to a public API adds `!` after the scope (`feat(executor)!: ...`) and a `BREAKING CHANGE:` footer.

### Types

| type | use for | PR label |
|---|---|---|
| `feat` | a new feature or API | `enhancement` |
| `fix` | a bug fix, a spec deviation, a crash | `bug` |
| `perf` | faster or smaller, no behaviour change | `perf` |
| `refactor` | restructuring, no behaviour change | `enhancement` |
| `test` | tests and baselines only (`tests/*.passing`) | — |
| `docs` | READMEs, the book (`mdbook/`), `EMBEDDING.md` | `documentation` |
| `build` / `ci` | Cargo manifests, dependencies, workflows | — |
| `chore` | releases and everything else | — |

### Scopes

The scope names the part of j8 the change is in, without the `j8` prefix:

`binding` `builtins` `bytecode` `compiler` `executor` `framework` `jit` `lockfree` `napi` `platform` `taskqueue` `macros`

or a feature inside them: `atomics` `buffer` `typed` `eval` `module` `shape` `json` `regexp` `gc` `wasm` `intl` `debugger` `test262` `release` `mdbook`.

Examples:

```
fix(atomics): wait and notify on shared backing queues
perf(module): store module table in GcCell to avoid O(N^2) cloning
feat(napi): implement node_api_create_external_string_{latin1,utf16}
test(test262): run synchronous Atomics tests across real agents
chore(release): prepare j8 0.6.2
```

## Branches and pull requests

- Branch from `main`; name the branch `<type>/<short-topic>` (`fix/eval-caller`, `perf/module-load-cache`).
- Prefer one pull request with several commits over many small pull requests; each commit is one topic and builds on its own. The PR title follows the commit format above.
- Link the issue in the PR description with `Fixes #N` so it is closed on merge and shows up under *Development*.
- The PR gets one label from the table above.

## Before you open a pull request

```sh
cargo check --workspace
cargo test --release --test test262          # no drop from tests/test262.passing
J8_TEST262_JIT=1 cargo test --release --test test262
cargo test --release --test wasmspec         # when wasm is touched
cargo test --release --test wasmjsapi        # when the WebAssembly JS API is touched
```

The test262, wasmspec and wasmjsapi baselines may only grow. When a change makes more tests pass, update the baseline (`J8_TEST262_UPDATE=1`, …) in a separate `test(...)` commit.

## Code conventions

- Private `mod`s, flat `pub use` exports; no `pub mod`.
- No `static` / `'static` (except `&'static str` in enums).
- Strings become enums right after deserialization; conversions go through `From` / `TryFrom`.
- No comments in source files; documentation lives in the READMEs and the book.


## Releases

Every release goes through a pull request and a tag; nobody runs `cargo publish` by hand.

- All crates share one version: `j8` and every crate under `crates/` take `version.workspace = true`. A release changes only `[workspace.package].version`, the `j8*` entries of `[workspace.dependencies]` and `Cargo.lock`.
- `tools/check-versions.sh [X.Y.Z]` checks that every crate is at one version, takes `version.workspace = true`, and depends on the other crates at that version. It runs on every pull request that touches a manifest (`versions` workflow) and in both release workflows against the tag.
- Never push a release tag by hand: tags come from publishing GitHub releases.
- Steps: draft a GitHub release `vX.Y.Z` ⇒ `chore(release): prepare j8 X.Y.Z` pull request ⇒ merge ⇒ publish a GitHub **pre-release** `vX.Y.Z-alpha.N` on the merge commit; the `j8 prerelease` workflow checks the versions and publishes every crate to crates.io as `X.Y.Z-alpha.N` ⇒ try the alpha from crates.io ⇒ publish the draft `vX.Y.Z` as a full release on the same commit; the `j8 release` workflow publishes every crate as `X.Y.Z`.
- While < 1.0: new features or API changes bump the minor version, fixes only the patch version.

## Issues

Use the issue templates. A bug report needs the smallest JS (or Rust embedding) that shows it, what j8 does, and what the spec or V8 does.
