use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{CodeKind, Error, HeapLimitCallback, ScriptKind, Source, Value};
use j8platform::DefaultPlatform;

const LIMIT: usize = 32 << 20;
const GROW_IN_A_MODULE: &str = "(function () { const keep = []; for (let i = 0; i < 65536; i++) keep.push(new Array(1000).fill(0)) })()";
const GROW_IN_A_CALLBACK: &str = "Promise.resolve().then(() => { const keep = []; for (let i = 0; i < 65536; i++) keep.push(new Array(1000).fill(0)) })";
const GARBAGE_IN_ONE_MODULE: &str = "let n = 0; for (let i = 0; i < 20000; i++) n += new Array(1000).fill(0).length; globalThis.made = n;";
const GARBAGE: &str = "(function () { let n = 0; for (let i = 0; i < 500; i++) n += new Array(1000).fill(0).length })()";

fn limited<R>(jit: bool, callback: Option<HeapLimitCallback<'static>>, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let js = set.spawn(executor, &Builtins);
        js.set_heap_limit(NonZeroUsize::new(LIMIT), callback);
        f(&js)
    })
}

fn run(js: &EventLoop<'_>, text: &str, kind: ScriptKind) -> Result<(), Error> {
    js.eval(&Source { text, file: "main.js" }, kind).and_then(|_| js.run())
}

fn collections(js: &EventLoop<'_>) -> u64 {
    js.enter(|a| a.mc.generation())
}

fn stops(text: &str, jit: bool) {
    limited(jit, None, |js| {
        let r = run(js, text, ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
        assert!(js.heap_used() < LIMIT, "the garbage left behind is collected: {}", js.heap_used());
        assert!(run(js, "globalThis.after = new Array(1000).fill(1).length", ScriptKind::Classic).is_ok(), "the loop stays usable");
    });
}

#[test]
fn growing_in_a_module_stops() {
    stops(GROW_IN_A_MODULE, false);
}

#[test]
fn growing_in_a_module_stops_compiled() {
    stops(GROW_IN_A_MODULE, true);
}

#[test]
fn growing_in_a_module_body_stops_compiled() {
    stops("{ const keep = []; for (let i = 0; i < 65536; i++) keep.push(new Array(1000).fill(0)) }", true);
}

#[test]
fn growing_in_a_promise_callback_stops() {
    stops(GROW_IN_A_CALLBACK, false);
}

#[test]
fn growing_in_a_promise_callback_stops_compiled() {
    stops(GROW_IN_A_CALLBACK, true);
}

#[test]
fn garbage_inside_one_module_is_collected_before_the_limit_stops_it() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            let r = run(js, GARBAGE_IN_ONE_MODULE, ScriptKind::Module);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(js.heap_used() < LIMIT, "jit {jit}: {}", js.heap_used());
            let made = js.eval(&Source { text: "globalThis.made", file: "check.js" }, ScriptKind::Classic).expect("the allocation loop stored its result");
            assert_eq!(js.enter(|a| a.local(&made).as_number()), Some(20_000_000.0), "jit {jit}");
        });
    }
}

#[test]
fn garbage_between_tasks_does_not_count() {
    limited(false, None, |js| {
        for _ in 0..100 {
            let r = run(js, GARBAGE, ScriptKind::Classic);
            assert!(r.is_ok(), "{:?}", r.err());
        }
    });
}

#[test]
fn a_steady_heap_is_not_collected_every_turn() {
    limited(false, None, |js| {
        assert!(run(js, "globalThis.keep = []", ScriptKind::Classic).is_ok());
        while js.heap_used() < LIMIT / 10 * 6 {
            let r = run(js, "for (let i = 0; i < 50; i++) keep.push(new Array(1000).fill(0))", ScriptKind::Classic);
            assert!(r.is_ok(), "{:?}", r.err());
        }
        let before = collections(js);
        for _ in 0..50 {
            let r = run(js, "globalThis.n = new Array(100).fill(0).length", ScriptKind::Classic);
            assert!(r.is_ok(), "{:?}", r.err());
        }
        let collected = collections(js) - before;
        assert!(collected < 10, "{collected} collections in 50 small turns");
    });
}

#[test]
fn garbage_made_outside_js_does_not_stop_the_next_task() {
    limited(false, None, |js| {
        js.enter(|a| {
            while a.mc.gc_scope().used() <= LIMIT {
                let _ = a.array((0..1000).map(|_| Value::Number(0.0)).collect());
            }
        });
        assert!(run(js, "globalThis.after = 1", ScriptKind::Classic).is_ok(), "the next task runs");
    });
}

#[test]
fn the_callback_raises_the_limit_and_it_goes_on() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let callback: HeapLimitCallback<'static> = Box::new(move |current, initial| {
        let mut calls = seen.lock().unwrap();
        calls.push((current, initial));
        if calls.len() == 1 { current * 2 } else { current }
    });
    limited(false, Some(callback), |js| {
        let r = run(js, "globalThis.keep = []; for (let i = 0; i < 65536; i++) keep.push(new Array(1000).fill(0))", ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
        assert!(js.heap_used() > LIMIT * 2, "it ran on past the first limit: {}", js.heap_used());
    });
    assert_eq!(*calls.lock().unwrap(), vec![(LIMIT, LIMIT), (LIMIT * 2, LIMIT)]);
}

fn raising_by_a_little(cap: usize, calls: &Arc<Mutex<Vec<usize>>>) -> HeapLimitCallback<'static> {
    let seen = Arc::clone(calls);
    Box::new(move |current, _initial| {
        seen.lock().unwrap().push(current);
        if current < cap { current + (1 << 20) } else { current }
    })
}

#[test]
fn the_callback_is_asked_again_while_it_raises_and_the_heap_is_still_over() {
    let big = "globalThis.big = new Array(8 << 20).fill(0); for (let i = 0; i < 1e6; i++) globalThis.n = i";
    let calls = Arc::new(Mutex::new(Vec::new()));
    limited(false, Some(raising_by_a_little(LIMIT * 8, &calls)), |js| {
        let r = run(js, big, ScriptKind::Module);
        assert!(r.is_ok(), "{:?}", r.err());
    });
    let asked = calls.lock().unwrap().len();
    assert!(asked > 1, "one jump past the limit asks until the limit holds the heap: asked {asked} times");

    let calls = Arc::new(Mutex::new(Vec::new()));
    limited(false, Some(raising_by_a_little(LIMIT + (4 << 20), &calls)), |js| {
        let r = run(js, big, ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    });
    let calls = calls.lock().unwrap();
    assert_eq!(calls.last(), Some(&(LIMIT + (4 << 20))), "the callback saw the call it declined: {calls:?}");
}

#[test]
fn growing_in_a_script_evaluated_safely_from_rust_stops() {
    limited(false, None, |js| {
        let r = js.enter(|a| a.eval_code_safe("const keep = []; for (;;) keep.push(new Array(1000).fill(0))", CodeKind::Script).map(drop));
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    });
}

fn wasm(wat: &str) -> String {
    let buf = wast::parser::ParseBuffer::new(wat).expect("lexes");
    let mut module = wast::parser::parse::<wast::Wat>(&buf).expect("parses");
    let bytes = module.encode().expect("encodes");
    format!("new Uint8Array([{}])", bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(","))
}

fn limited_wasm<R>(jit: bool, callback: Option<HeapLimitCallback<'static>>, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let wasm = j8executor::WebAssembly::from(Builtins);
        let wasm = match executor.wasm_tier() {
            Some(t) => wasm.with_tier(t),
            None => wasm,
        };
        let js = set.spawn(executor, &wasm);
        js.set_heap_limit(NonZeroUsize::new(LIMIT), callback);
        f(&js)
    })
}

fn recording(calls: &Arc<Mutex<Vec<(usize, usize)>>>) -> HeapLimitCallback<'static> {
    let seen = Arc::clone(calls);
    Box::new(move |current, initial| {
        seen.lock().unwrap().push((current, initial));
        current
    })
}

fn grow_from_js(keep: bool) -> String {
    let grow = "for (let i = 0; i < 8192; i++) m.grow(1);";
    if keep { format!("globalThis.m = new WebAssembly.Memory({{ initial: 1 }}); {grow}") } else { format!("(function () {{ const m = new WebAssembly.Memory({{ initial: 1 }}); {grow} }})()") }
}

fn grow_in_wasm(pages: u32, keep: bool) -> String {
    let module = wasm(
        r#"(module
            (memory (export "m") 1)
            (func (export "fill") (param $pages i32) (result i32)
                (loop $more
                    (if (i32.ne (memory.grow (i32.const 1)) (i32.const -1))
                        (then (br_if $more (i32.lt_u (memory.size) (local.get $pages))))))
                (memory.size)))"#,
    );
    let make = format!("new WebAssembly.Instance(new WebAssembly.Module({module}))");
    if keep {
        format!("globalThis.instance = {make}; globalThis.pages = instance.exports.fill({pages})")
    } else {
        format!("globalThis.pages = (function () {{ return {make}.exports.fill({pages}) }})()")
    }
}

#[test]
fn wasm_memory_grown_from_js_counts() {
    for jit in [false, true] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        limited_wasm(jit, Some(recording(&calls)), |js| {
            let r = run(js, &grow_from_js(true), ScriptKind::Module);
            assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {:?}", r.as_ref().err());
            assert!((LIMIT / 8 * 7..=LIMIT).contains(&js.external_memory()), "jit {jit}: the memory grew up to the limit and no further: {}", js.external_memory());
        });
        assert_eq!(calls.lock().unwrap().first(), Some(&(LIMIT, LIMIT)), "jit {jit}: the callback heard of it");
    }
}

#[test]
fn wasm_memory_grown_in_wasm_counts() {
    for jit in [false, true] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        limited_wasm(jit, Some(recording(&calls)), |js| {
            let r = run(js, &grow_in_wasm(8192, true), ScriptKind::Module);
            assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {:?}", r.as_ref().err());
            assert!((LIMIT / 8 * 7..=LIMIT).contains(&js.external_memory()), "jit {jit}: the memory grew up to the limit and no further: {}", js.external_memory());
        });
        assert_eq!(calls.lock().unwrap().first(), Some(&(LIMIT, LIMIT)), "jit {jit}: the callback heard of it");
    }
}

#[test]
fn wasm_memory_left_behind_is_collected() {
    for jit in [false, true] {
        for text in [grow_from_js(false), grow_in_wasm(8192, false)] {
            limited_wasm(jit, None, |js| {
                let r = run(js, &text, ScriptKind::Module);
                assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {:?}", r.as_ref().err());
                assert!(run(js, "globalThis.after = new Array(1000).fill(1).length", ScriptKind::Classic).is_ok(), "jit {jit}: the loop stays usable");
                assert_eq!(js.external_memory(), 0, "jit {jit}: the memory left behind is collected");
            });
        }
    }
}

#[test]
fn the_callback_raises_the_limit_for_wasm_memory() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    let callback: HeapLimitCallback<'static> = Box::new(move |current, initial| {
        seen.lock().unwrap().push((current, initial));
        current * 4
    });
    limited_wasm(false, Some(callback), |js| {
        let r = run(js, &grow_in_wasm(1024, false), ScriptKind::Module);
        assert!(r.is_ok(), "{:?}", r.err());
        let pages = js.eval(&Source { text: "globalThis.pages", file: "check.js" }, ScriptKind::Classic).map(|v| js.enter(|a| a.local(&v).as_number()));
        assert!(matches!(pages, Ok(Some(1024.0))), "it grew past the first limit: {pages:?}");
    });
    assert_eq!(calls.lock().unwrap().first(), Some(&(LIMIT, LIMIT)));
}

#[test]
fn garbage_made_in_one_long_wasm_call_is_bounded() {
    let module = wasm(
        r#"(module
            (type $box (struct (field i64)))
            (func (export "churn") (param $n i32)
                (loop $more
                    (drop (struct.new $box (i64.extend_i32_u (local.get $n))))
                    (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))"#,
    );
    let text = format!("const {{ churn }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; churn(10_000_000)");
    limited_wasm(false, None, |js| {
        let r = run(js, &text, ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
        assert!(js.heap_used() < LIMIT, "the garbage left behind is collected: {}", js.heap_used());
    });
}

#[test]
fn garbage_memories_are_collected_before_the_limit_stops_them() {
    let module = wasm("(module (memory 64))");
    for jit in [false, true] {
        limited_wasm(jit, None, |js| {
            let made = format!(
                "for (let i = 0; i < 100; i++) new WebAssembly.Memory({{ initial: 64 }}); const m = new WebAssembly.Module({module}); for (let i = 0; i < 100; i++) new WebAssembly.Instance(m)"
            );
            let r = run(js, &made, ScriptKind::Module);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
        });
    }
}
