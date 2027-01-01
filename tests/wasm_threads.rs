//! WebAssembly on several threads: each has an isolate of its own, and instances of one module over one shared memory.

use std::num::NonZeroUsize;
use std::thread;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WasmMemoryHandle, WasmModuleHandle, WebAssembly};
use j8framework::{CreateParams, ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const THREADS: i32 = 4;

/// 0 is a mutex and 8 what it protects, 16 is counted by an atomic operator, 24 and 32 are for threads to wait for each other.
const MODULE: &str = r#"(module
    (import "env" "memory" (memory 1 1000 shared))
    (func $lock
        (loop $again
            (if (i32.atomic.rmw.cmpxchg (i32.const 0) (i32.const 0) (i32.const 1))
                (then (drop (memory.atomic.wait32 (i32.const 0) (i32.const 1) (i64.const -1))) (br $again)))))
    (func $unlock (i32.atomic.store (i32.const 0) (i32.const 0)) (drop (memory.atomic.notify (i32.const 0) (i32.const 1))))
    (func (export "count") (param $n i32)
        (loop $more
            (call $lock)
            (i32.store (i32.const 8) (i32.add (i32.load (i32.const 8)) (i32.const 1)))
            (call $unlock)
            (drop (i32.atomic.rmw.add (i32.const 16) (i32.const 1)))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1))))))
    (func (export "grow") (result i32) (local $at i32)
        (local.set $at (i32.shl (memory.grow (i32.const 1)) (i32.const 16)))
        (drop (i32.atomic.rmw.add (local.get $at) (i32.const 1)))
        (local.get $at))
    (func (export "wait") (result i32) (memory.atomic.wait32 (i32.const 24) (i32.const 0) (i64.const 20000000000)))
    (func (export "wake") (result i32) (memory.atomic.notify (i32.const 24) (i32.const -1)))
    (func (export "turn") (param i32) (result i32)
        (drop (i32.atomic.rmw.add (i32.const 32) (i32.const 1)))
        (loop (br_if 0 (i32.ne (i32.load (i32.const 32)) (local.get 0))))
        (i32.load offset=4 (i32.load (i32.const 36)))))"#;

struct Shared {
    module: WasmModuleHandle,
    memory: WasmMemoryHandle,
}

fn with_js<R>(may_block: bool, jit: bool, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let params = CreateParams { allow_atomics_wait: may_block, ..CreateParams::default() };
        let executor = if jit { Executor::default().with_tier(Jit::from(0)) } else { Executor::default() };
        f(&set.spawn_with_params(executor, &WebAssembly::from(Builtins), params))
    })
}

fn text(js: &EventLoop<'_>, script: &str) -> String {
    let v = js.eval(&Source { text: script, file: "threads.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{script}: {e:?}"));
    js.enter(|a| {
        let v = a.local(&v);
        a.to_string(v).expect("a string").as_str().to_owned()
    })
}

fn made(js: &EventLoop<'_>) -> Shared {
    let buf = wast::parser::ParseBuffer::new(MODULE).expect("tokens");
    let bytes = wast::parser::parse::<wast::Wat<'_>>(&buf).unwrap_or_else(|e| panic!("{e}")).encode().expect("a module");
    let value = |script: &str| js.eval(&Source { text: script, file: "made.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{e:?}"));
    let module = value(&format!("new WebAssembly.Module(new Uint8Array({bytes:?}))"));
    let memory = value("new WebAssembly.Memory({ initial: 1, maximum: 1000, shared: true })");
    js.enter(|a| Shared { module: WasmModuleHandle::of(a.local(&module)).expect("a module"), memory: WasmMemoryHandle::of(a.local(&memory)).expect("a shared memory") })
}

fn receive(js: &EventLoop<'_>, shared: &Shared) {
    js.enter(|a| {
        let (module, memory) = (shared.module.module(a)?, shared.memory.memory(a)?);
        a.set_named(Value::Object(a.context.global), "module", module.into())?;
        a.set_named(Value::Object(a.context.global), "memory", memory.into())
    })
    .expect("a module and a memory of this realm");
    text(js, "globalThis.cells = () => new Int32Array(memory.buffer); globalThis.wasm = new WebAssembly.Instance(module, { env: { memory } }).exports; ''");
}

/// What `script` gives on each of the threads, where `k` is the number of the thread.
fn everywhere(jit: bool, shared: &Shared, script: &str) -> Vec<String> {
    thread::scope(|s| {
        let all: Vec<_> = (0..THREADS)
            .map(|k| {
                s.spawn(move || {
                    with_js(true, jit, |js| {
                        receive(js, shared);
                        text(js, &format!("globalThis.k = {k}; {script}"))
                    })
                })
            })
            .collect();
        all.into_iter().map(|t| t.join().expect("the thread ends")).collect()
    })
}

#[test]
fn a_mutex_and_atomic_operators_count_every_step_of_every_thread() {
    for jit in [false, true] {
        let shared = with_js(true, jit, made);
        everywhere(jit, &shared, "wasm.count(5000)");
        let sum = with_js(true, jit, |js| {
            receive(js, &shared);
            text(js, "[cells()[2], cells()[4], cells()[0]].join()")
        });
        assert_eq!(sum, format!("{0},{0},0", 5000 * THREADS));
    }
}

#[test]
fn each_thread_that_grows_the_memory_has_pages_of_its_own() {
    for jit in [false, true] {
        let shared = with_js(true, jit, made);
        let lists = everywhere(jit, &shared, "const mine = []; for (let i = 0; i < 100; i++) mine.push(wasm.grow() / 65536); mine.join()");
        let mut pages: Vec<i32> = lists.iter().flat_map(|l| l.split(',')).map(|n| n.parse().expect("a number")).collect();
        pages.sort_unstable();
        assert_eq!(pages, (1..=100 * THREADS).collect::<Vec<_>>());
        with_js(true, jit, |js| {
            receive(js, &shared);
            assert_eq!(text(js, "const all = cells(); let once = 0; for (let p = 1; p <= 400; p++) once += all[p * 16384]; [once, memory.buffer.byteLength / 65536].join()"), "400,401");
        });
    }
}

/// The loop that waits reads nothing but the memory it knows, which grows meanwhile.
#[test]
fn a_loop_reaches_what_another_thread_grew() {
    for jit in [false, true] {
        let shared = with_js(true, jit, made);
        let got = everywhere(
            jit,
            &shared,
            "if (k > 0) wasm.turn(4); else { while (Atomics.load(cells(), 8) < 3); const at = memory.grow(1) * 65536; cells()[at / 4 + 1] = 42; cells()[9] = at; wasm.turn(4) }",
        );
        assert_eq!(got, ["42"; 4]);
    }
}

#[test]
fn who_waits_in_wasm_is_woken_from_js_and_the_other_way_round() {
    for jit in [false, true] {
        let shared = with_js(true, jit, made);
        let got = everywhere(jit, &shared, "if (k === 0) { let n = 0; while (n < 3) n += Atomics.notify(cells(), 6); n } else if (k === 1) Atomics.wait(cells(), 6, 0, 20000); else wasm.wait()");
        assert_eq!(got, ["3", "ok", "0", "0"]);
        let got = everywhere(jit, &shared, "if (k === 0) { let n = 0; while (n < 3) n += wasm.wake(); n } else if (k === 1) Atomics.wait(cells(), 6, 0, 20000); else wasm.wait()");
        assert_eq!(got, ["3", "ok", "0", "0"]);
    }
}

#[test]
fn a_wait_ends_by_itself_or_is_not_one() {
    for jit in [false, true] {
        with_js(true, jit, |js| {
            let shared = made(js);
            receive(js, &shared);
            assert_eq!(text(js, "cells()[6] = 1; wasm.wait()"), "1", "not what was expected");
        });
        with_js(false, jit, |js| {
            let shared = made(js);
            receive(js, &shared);
            assert_eq!(text(js, "try { wasm.wait() } catch (e) { String(e) }"), "RuntimeError: Atomics.wait cannot be called in this context");
        });
    }
}

#[test]
fn only_a_shared_memory_itself_has_a_handle() {
    for jit in [false, true] {
        with_js(true, jit, |js| {
            for none in ["new WebAssembly.Memory({ initial: 1 })", "Object.create(new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true }))", "new SharedArrayBuffer(8)", "1"] {
                let v = js.eval(&Source { text: none, file: "none.js" }, ScriptKind::Classic).expect("a value");
                assert!(js.enter(|a| WasmMemoryHandle::of(a.local(&v)).is_none()), "{none}");
            }
            let shared = made(js);
            receive(js, &shared);
            text(js, "globalThis.first = memory; cells()[1] = 5; ''");
            receive(js, &shared);
            assert_eq!(text(js, "[first === memory, memory instanceof WebAssembly.Memory, cells()[1], first.grow(1), memory.buffer.byteLength].join()"), "false,true,5,1,131072");
        });
    }
}
