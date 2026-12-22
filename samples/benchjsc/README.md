# benchjsc

**English** · [简体中文](README.zh-CN.md)

Runs the same JavaScript benchmarks as [benchv8](../benchv8) (`../benchv8/bench/*.js`) on
[j8](https://github.com/0x00-Community/j8), JavaScriptCore with its JIT off (`JSC_useJIT=false`, LLInt only) and
JavaScriptCore with its JIT, and prints the comparison.

```sh
cd samples/benchjsc
cargo run --release                     # all three engines, comparison table
cargo run --release -- --engine j8      # only one: j8 / jsc / jsc-nojit
cargo run --release -- --runs 10        # runs per benchmark, the shortest is kept (default 5)
```

- JavaScriptCore is WebKitGTK's system library, used through its C API: install the runtime package
  (`libjavascriptcoregtk-6.0-1` on Debian / Ubuntu); the -dev package isn't needed, the library is linked by file name.
  On macOS it is the system's framework, whose `jsc` and `jsc-nojit` columns come out the same: it seems to give this program no JIT
- j8 runs with its JIT (`J8_NOJIT=1`: the interpreter only)
- Each engine runs in its own child process (JSC reads its `JSC_*` options once per process); timing covers
  compile + execute, each run in a fresh global context
- Every script's completion value is checked against `../benchv8/bench/expected.tsv`; a wrong one, an error or a missing time fails the run
- A workspace of its own (excluded from the root workspace)

## License

BSD-3-Clause, as part of [j8](https://github.com/0x00-Community/j8).
