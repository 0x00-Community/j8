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

const NESTED: &str = "function check(a, e, d) { if (a !== e) throw new Error(d) }; let n = 0; for (let i = 0; i < 2000000; i++) { check(i & 1, i & 1, `prefix length ${i % 70}, destination length ${i % 330}: byte at index ${i} modified`); n++ }; n";
const NESTED_LIMIT: usize = 256 << 20;

struct Page;

#[j8::object("page")]
impl Page {
    #[expect(clippy::needless_pass_by_value, reason = "natives take their arguments by value, as a host's runScript does")]
    fn run_script<'scope>(a: &mut j8framework::Scope<'scope, '_>, source: String) -> Result<Value<'scope>, Error> {
        a.eval_code_safe(&source, CodeKind::Script)
    }
}

j8::runtime! {
    PageHost {
        globals: [Page],
    }
}

fn nested_runs_to_the_end(jit: bool, host: bool) {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let text = if host { format!("page.runScript({NESTED:?})") } else { format!("(0, eval)({NESTED:?})") };
        let (r, used) = if host {
            let rt = j8::Runtime::on::<PageHost>(set, executor).expect("runtime");
            rt.set_heap_limit(NonZeroUsize::new(NESTED_LIMIT), None);
            let r = rt.eval(&text, "nested.js").map(|g| rt.enter(|a| a.local(&g).as_number()));
            (r, rt.enter(|a| a.mc.gc_scope().used()))
        } else {
            let js = set.spawn(executor, &Builtins);
            js.set_heap_limit(NonZeroUsize::new(NESTED_LIMIT), None);
            let r = js.eval(&Source { text: &text, file: "nested.js" }, ScriptKind::Classic).map(|g| js.enter(|a| a.local(&g).as_number()));
            (r, js.heap_used())
        };
        assert_eq!(r.as_ref().ok().copied().flatten(), Some(2_000_000.0), "jit {jit}, host {host}: {:?}", r.err());
        assert!(used < NESTED_LIMIT, "jit {jit}, host {host}: {used}");
    });
}

#[test]
fn garbage_in_indirect_eval_is_collected_before_it_returns() {
    nested_runs_to_the_end(false, false);
}

#[test]
fn garbage_in_indirect_eval_is_collected_before_it_returns_compiled() {
    nested_runs_to_the_end(true, false);
}

#[test]
fn garbage_in_a_script_a_host_native_runs_safely_is_collected_before_it_returns() {
    nested_runs_to_the_end(false, true);
}

#[test]
fn garbage_in_a_script_a_host_native_runs_safely_is_collected_before_it_returns_compiled() {
    nested_runs_to_the_end(true, true);
}

/// Makes about 50 MB of garbage, more than the limit has room for.
const CHURN: &str = "globalThis.churn = (v) => { let s = 0; for (let i = 0; i < 30000; i++) s += new Array(200).fill(i).length; return v };";

/// Ways the engine calls back.
const CALLBACKS: &[(&str, &str)] = &[
    ("after an await", "(async () => { await 1; churn() })()"),
    ("a generator", "function* g() { churn(); yield 1 } [...g()]"),
    ("a then callback", "Promise.resolve().then(() => churn())"),
    ("a finally callback", "Promise.resolve().finally(() => churn())"),
    ("a promise's executor", "new Promise((r) => { churn(); r() })"),
    ("a getter", "({ get a() { return churn() } }).a"),
    ("a getter by key", "const k = 'a'; ({ get a() { return churn() } })[k]"),
    ("a class's getter", "new (class { get a() { return churn() } })().a"),
    ("a getter called", "({ get a() { return churn(() => 1) } }).a()"),
    ("a destructured getter", "const { a } = { get a() { return churn() } }"),
    ("a setter", "({ set a(v) { churn() } }).a = 1"),
    ("a setter by key", "const k = 'a'; ({ set a(v) { churn() } })[k] = 1"),
    ("a private getter", "new (class { get #a() { return churn() } b() { return this.#a } })().b()"),
    ("forEach", "[1].forEach(() => churn())"),
    ("map", "[1].map(() => churn())"),
    ("sort", "[2, 1].sort((a, b) => churn(a - b))"),
    ("find", "[1].find(() => churn())"),
    ("reduce", "[1, 2].reduce(() => churn())"),
    ("reduceRight", "[1, 2].reduceRight(() => churn())"),
    ("flatMap", "[1].flatMap(() => churn())"),
    ("Array.from", "Array.from([1], () => churn())"),
    ("Map.forEach", "new Map([[1, 2]]).forEach(() => churn())"),
    ("Set.forEach", "new Set([1]).forEach(() => churn())"),
    ("replace", "'a'.replace(/a/, () => churn('b'))"),
    ("replace text", "'a'.replace('a', () => churn('b'))"),
    ("replaceAll", "'aa'.replaceAll(/a/g, () => churn('b'))"),
    ("JSON.parse", "JSON.parse('[1]', (k, v) => churn(v))"),
    ("Reflect.apply", "Reflect.apply(churn, null, [])"),
    ("call", "churn.call(null)"),
    ("apply", "churn.apply(null, [])"),
    ("bind", "churn.bind(null)()"),
    ("a proxy's get", "new Proxy({}, { get() { return churn() } }).a"),
    ("a proxy's set", "new Proxy({}, { set() { return churn(true) } }).a = 1"),
    ("a proxy's apply", "new Proxy(churn, { apply() { return churn() } })()"),
    ("an iterator", "for (const x of { [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) }) ;"),
    ("a constructor", "new (class { constructor() { churn() } })()"),
    ("a construct trap", "new (new Proxy(class {}, { construct() { churn(); return {} } }))()"),
    ("an apply trap's target", "new Proxy(churn, {})()"),
    ("an async function before its await", "(async () => { churn() })()"),
    ("an async generator", "async function* g() { churn(); yield 1 } g().next()"),
    ("Promise.try", "Promise.try(() => churn())"),
    ("a derived constructor", "new (class extends Array { constructor() { super(); churn() } })()"),
    ("Reflect.construct", "Reflect.construct(function () { churn() }, [])"),
];

#[test]
fn garbage_inside_a_callback_is_collected_before_the_limit_stops_it() {
    std::thread::scope(|scope| {
        for part in CALLBACKS.chunks(CALLBACKS.len().div_ceil(4)) {
            scope.spawn(move || {
                for (what, text) in part {
                    limited(false, None, |js| {
                        assert!(run(js, CHURN, ScriptKind::Classic).is_ok());
                        let before = collections(js);
                        let r = run(js, text, ScriptKind::Module);
                        assert!(r.is_ok(), "{what}: {:?}", r.err());
                        assert!(collections(js) - before > 5, "{what}: {} collections", collections(js) - before);
                    });
                }
            });
        }
    });
}

#[test]
fn large_garbage_is_collected_before_the_limit_stops_it() {
    for jit in [false, true] {
        for length in [200, 1000, 2000, 3000, 100_000] {
            limited(jit, None, |js| {
                let made = (80 << 20) / (length * 8);
                let r = run(js, &format!("let last; for (let i = 0; i < {made}; i++) last = new Array({length}).fill(i)"), ScriptKind::Module);
                assert!(r.is_ok(), "length {length} jit {jit}: {:?}", r.err());
            });
        }
    }
}

#[test]
fn entries_of_a_weak_map_that_nothing_else_holds_do_not_reach_the_limit() {
    let made = |value: &str| format!("const wm = new WeakMap(); for (let i = 0; i < 4000; i++) {{ const k = {{}}; wm.set(k, {{ {value} big: new Array(2000).fill(i) }}) }}");
    for jit in [false, true] {
        for value in ["", "k,"] {
            limited(jit, None, |js| {
                let r = run(js, &made(value), ScriptKind::Module);
                assert!(r.is_ok(), "value {value:?} jit {jit}: {:?}", r.err());
            });
        }
    }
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

/// Grows a memory to what the limit leaves; the refusal is the script's to handle, and the isolate goes on.
fn wasm_memory_stops_at_the_limit(text: &str, refused: fn(&Result<(), Error>) -> bool) {
    for jit in [false, true] {
        let calls = Arc::new(Mutex::new(Vec::new()));
        limited_wasm(jit, Some(recording(&calls)), |js| {
            let r = run(js, text, ScriptKind::Module);
            assert!(refused(&r), "jit {jit}: {:?}", r.as_ref().err());
            assert!((LIMIT / 8 * 7..=LIMIT).contains(&js.external_memory()), "jit {jit}: the memory grew up to the limit and no further: {}", js.external_memory());
            // less than a page is left, which may be too little for one more script
            js.set_heap_limit(NonZeroUsize::new(LIMIT * 2), None);
            assert!(run(js, "globalThis.after = 1", ScriptKind::Classic).is_ok(), "jit {jit}: the isolate goes on");
        });
        assert_eq!(calls.lock().unwrap().first(), Some(&(LIMIT, LIMIT)), "jit {jit}: the callback heard of it");
    }
}

#[test]
fn wasm_memory_grown_from_js_counts() {
    wasm_memory_stops_at_the_limit(&grow_from_js(true), |r| matches!(r, Err(Error::Exception)));
}

#[test]
fn wasm_memory_grown_in_wasm_counts() {
    wasm_memory_stops_at_the_limit(&grow_in_wasm(8192, true), Result::is_ok);
}

#[test]
fn wasm_memory_left_behind_is_collected() {
    for jit in [false, true] {
        for text in [grow_from_js(false), grow_in_wasm(8192, false)] {
            limited_wasm(jit, None, |js| {
                let _refused = run(js, &text, ScriptKind::Module);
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

fn left(js: &EventLoop<'_>) -> usize {
    js.enter(|a| a.stop.request_full_collect());
    assert!(run(js, "for (let i = 0; i < 10; i++) ({});", ScriptKind::Classic).is_ok());
    js.heap_used()
}

/// What a WebAssembly array or table holds is in what the heap uses until it dies; one there can be no memory for is an error, not the end of the process.
#[test]
fn wasm_arrays_and_tables_count() {
    const ELEMENTS: usize = 1_000_000;
    let module = wasm(
        r#"(module (type $a (array (mut i64))) (type $r (array (mut anyref))) (type $v (array (mut v128))) (global $held (mut anyref) (ref.null any))
            (func (export "none") (global.set $held (ref.null any)))
            (func (export "words") (param i32) (global.set $held (array.new $a (i64.const 7) (local.get 0))))
            (func (export "refs") (param i32) (global.set $held (array.new_default $r (local.get 0))))
            (func (export "vectors") (param i32) (global.set $held (array.new_default $v (local.get 0)))))"#,
    );
    let table = wasm(&format!("(module (table {ELEMENTS} funcref))"));
    for jit in [false, true] {
        limited_wasm(jit, None, |js| {
            let setup = format!("globalThis.made = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; globalThis.tabled = new WebAssembly.Module({table});");
            assert!(run(js, &setup, ScriptKind::Classic).is_ok());
            let before = left(js);
            for (make, each) in [
                (format!("made.words({ELEMENTS})"), 8),
                (format!("made.refs({ELEMENTS})"), 16),
                (format!("made.vectors({ELEMENTS})"), 16),
                (format!("globalThis.held = new WebAssembly.Table({{ element: 'anyfunc', initial: {ELEMENTS} }})"), 16),
                (format!("globalThis.held = new WebAssembly.Table({{ element: 'anyfunc', initial: 1 }}); held.grow({ELEMENTS} - 1)"), 16),
                ("globalThis.held = new WebAssembly.Instance(tabled)".into(), 16),
            ] {
                assert!(run(js, &make, ScriptKind::Classic).is_ok(), "jit {jit}: {make}");
                let held = left(js) - before;
                assert!((ELEMENTS * each..ELEMENTS * each + 200_000).contains(&held), "jit {jit}: {make}: {held}");
                assert!(run(js, "made.none(); globalThis.held = null", ScriptKind::Classic).is_ok());
                assert!(left(js) < before + 200_000, "jit {jit}: {make}: it is given back");
            }
            for make in ["words", "refs", "vectors"] {
                for n in ["4294967295", "2147483648", "536870912"] {
                    let r = run(js, &format!("{{ let said = ''; try {{ made.{make}({n}) }} catch (e) {{ said = e.name }} if (said !== 'RuntimeError') throw said }}"), ScriptKind::Classic);
                    assert!(r.is_ok(), "jit {jit}: {make} {n}: {:?}", r.err());
                }
            }
        });
    }
}

fn outside(js: &EventLoop<'_>) -> usize {
    left(js);
    js.external_memory()
}

/// A compiled module counts as a buffer does until nothing uses it, so making them over and over does not take memory without end.
#[test]
fn compiled_modules_count() {
    let functions = "(func (param i32) (result i32) (i32.add (local.get 0) (i32.const 1)) (i32.mul (i32.const 3)))".repeat(20_000);
    let module = wasm(&format!("(module {functions})"));
    limited_wasm(false, None, |js| {
        assert!(run(js, &format!("globalThis.bytes = {module};"), ScriptKind::Classic).is_ok());
        assert!(run(js, "globalThis.made = new WebAssembly.Module(bytes);", ScriptKind::Classic).is_ok());
        let with = outside(js);
        assert!(run(js, "globalThis.made = null;", ScriptKind::Classic).is_ok());
        let without = outside(js);
        assert!(with > without + 20_000 * 100, "{with} and {without}");
        assert!(run(js, "for (let i = 0; i < 40; i++) new WebAssembly.Module(bytes);", ScriptKind::Classic).is_ok(), "dropped ones are collected");
        assert!(outside(js) < without + 20_000 * 50);
        let r = run(js, "(() => { const kept = []; for (let i = 0; i < 1000; i++) kept.push(new WebAssembly.Module(bytes)) })()", ScriptKind::Classic);
        assert!(r.is_err(), "kept ones meet the limit");
        assert!(outside(js) < LIMIT / 2, "{}", js.external_memory());
    });
}

/// A table that functions are added to one by one is not copied for each of them, which would take all the time there is to collect what that leaves.
#[test]
fn a_table_grows_in_few_steps() {
    limited_wasm(false, None, |js| {
        let text = "{ const t = new WebAssembly.Table({ initial: 50000, maximum: 80010, element: 'externref' }, 'a'); for (let i = 0; i < 30000; i++) if (t.grow(1, i) !== 50000 + i) throw i;
            let past; try { t.grow(11) } catch (e) { past = e }
            if (!(past instanceof RangeError) || t.grow(10, 'z') !== 80000 || t.length !== 80010) throw t.length;
            if (t.get(0) + t.get(49999) + t.get(50000) + t.get(79999) + t.get(80000) + t.get(80009) !== 'aa029999zz') throw 'cells' }";
        let collections = |js: &EventLoop<'_>| js.enter(|a| a.mc.gc_scope().stats().collections);
        let before = collections(js);
        let r = run(js, text, ScriptKind::Classic);
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(collections(js) - before < 10, "{}", collections(js) - before);
    });
}

/// Where buffers have room of their own a module takes of it, so that one larger than the heap may become compiles, and one larger than the room does not.
#[test]
fn a_module_takes_the_room_of_buffers() {
    let functions = "(func (param i32) (result i32) (i32.add (local.get 0) (i32.const 1)) (i32.mul (i32.const 3)))".repeat(20_000);
    let module = wasm(&format!("(module {functions})"));
    limited_wasm(false, None, |js| {
        assert!(run(js, &format!("globalThis.bytes = {module};"), ScriptKind::Classic).is_ok());
        let heap = left(js) + (1 << 20);
        js.set_heap_limit(NonZeroUsize::new(heap), None);
        for (room, fits) in [(LIMIT, true), (1 << 20, false)] {
            js.set_heap_room(Some(Box::new(move |granted, want| if want <= room { want } else { granted })));
            let r = run(js, "new WebAssembly.Module(bytes);", ScriptKind::Classic);
            assert_eq!(r.is_ok(), fits, "{room}: {:?}", r.err());
            left(js);
        }
    });
}

/// Three bytes of a module's type section are many times that in memory, and the types of a realm stay with it.
#[test]
fn types_and_instances_count() {
    let types = wasm(&format!("(module {})", "(type (func))".repeat(200_000)));
    let distinct = "const distinct = seed => { const b = [0, 97, 115, 109, 1, 0, 0, 0]; const leb = n => { const o = []; do { o.push(n > 127 ? (n & 127) | 128 : n); n >>>= 7 } while (n); return o };
        const t = []; for (let i = 0; i < 2000; i++) { const p = []; for (let k = 0, x = seed * 2000 + i; k < 24; k++, x >>>= 1) p.push(x & 1 ? 127 : 126); t.push(96, 24, ...p, 0) }
        const body = [...leb(2000), ...t]; return new Uint8Array([...b, 1, ...leb(body.length), ...body]) };";
    limited_wasm(false, None, |js| {
        assert!(run(js, &format!("globalThis.bytes = {types}; globalThis.made = new WebAssembly.Module(bytes);"), ScriptKind::Classic).is_ok());
        let (with, code) = (left(js), outside(js));
        assert!(run(js, "new WebAssembly.Instance(made); globalThis.one = new WebAssembly.Instance(made)", ScriptKind::Classic).is_ok());
        let instance = left(js) - with;
        assert!((800_000..1_000_000).contains(&instance), "{instance}");
        assert!(run(js, "globalThis.made = globalThis.one = null;", ScriptKind::Classic).is_ok());
        let without = outside(js);
        assert!(code > without + 200_000 * 40, "{code} and {without}");
    });
    for tried in
        ["new WebAssembly.Module(distinct(i))", "WebAssembly.validate(distinct(i))", "new WebAssembly.Tag({ parameters: Array.from({ length: 1000 }, (_, k) => i >> k % 13 & 1 ? 'i32' : 'i64') })"]
    {
        limited_wasm(false, None, |js| {
            let text = format!(
                "{distinct} globalThis.refused = 0; for (let i = 0; i < 8000 && refused < 20; i++) {{ try {{ {tried} }} catch (e) {{ if (!(e instanceof RangeError)) throw e; refused++ }} }} if (refused < 20) throw 'none refused'"
            );
            let r = run(js, &text, ScriptKind::Classic);
            assert!(matches!(r, Ok(()) | Err(Error::Terminated)), "{tried}: {:?}", r.err());
            assert!(js.heap_used() < 2 * LIMIT + LIMIT / 4, "{tried}: the types of what is gone stay, up to the limit: {}", js.heap_used());
        });
    }
}

/// Nothing is collected inside a call into WebAssembly, so what it makes and drops counts: one that would take the heap past twice the limit is refused.
/// A table that grows leaves little behind.
#[test]
fn large_garbage_made_in_one_long_wasm_call_is_refused() {
    let module = wasm(
        r#"(module (type $a (array (mut i64))) (table $t 1 100000 funcref) (memory 1)
            (func (export "arrays") (param $n i32) (result i32)
                (loop $more (drop (array.new_default $a (i32.const 100000))) (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
                (i32.const 1))
            (func (export "tables") (param $n i32) (result i32)
                (loop $more
                    (if (i32.eq (table.grow $t (ref.null func) (i32.const 100)) (i32.const -1)) (then (return (i32.const 0))))
                    (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
                (i32.const 1)))"#,
    );
    for jit in [false, true] {
        limited_wasm(jit, None, |js| {
            let text = format!(
                "const {{ arrays, tables }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports;
                if (arrays(30) !== 1) throw 'less than the limit';
                let said = '';
                try {{ arrays(2000) }} catch (e) {{ said = e.name + ': ' + e.message }}
                if (said !== 'RuntimeError: no memory for an object') throw 'arrays: ' + said;
                globalThis.after = () => {{ if (tables(900) !== 1) throw 'the steps of a table were kept until it was refused' }};"
            );
            let r = run(js, &text, ScriptKind::Module);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(left(js) < LIMIT / 4, "jit {jit}: what it left behind is collected: {}", js.heap_used());
            let r = run(js, "after()", ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(left(js) < LIMIT / 4, "jit {jit}: what it left behind is collected: {}", js.heap_used());
        });
    }
}

/// A program of WebAssembly that runs for long and calls the host often, as one with files does, leaves garbage in the host's functions.
#[test]
fn garbage_the_host_makes_in_one_long_wasm_call_is_collected() {
    let module = wasm(
        r#"(module (import "host" "read" (func $read (param i32) (result i32)))
            (func (export "main") (param $n i32) (result i32) (local $sum i32)
                (loop $more (local.set $sum (i32.add (local.get $sum) (call $read (local.get $n)))) (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
                (local.get $sum)))"#,
    );
    let text = format!(
        "const {{ main }} = new WebAssembly.Instance(new WebAssembly.Module({module}), {{ host: {{ read: n => ('/a/b/' + n).split('/').map(part => [part, part.length]).length }} }}).exports;
        (() => {{ if (main(1_000_000) !== 4_000_000) throw 'sum' }})()"
    );
    limited_wasm(false, None, |js| {
        let r = run(js, &text, ScriptKind::Classic);
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(left(js) < LIMIT / 4, "{}", js.heap_used());
    });
}

const REFERENCES: &str = r#"(module
    (type $node (struct (field $v i32) (field $next (mut (ref null $node)))))
    (type $un (func (param i32) (result i32)))
    (import "host" "churn" (func $churn (param i32) (result i32)))
    (import "host" "same" (func $same (param externref externref) (result i32)))
    (import "host" "fail" (func $fail (param i32)))
    (import "host" "again" (func $again (param i32 externref) (result i32)))
    (tag $t (param i32 externref))
    (table $fs (export "fs") 4 funcref)
    (elem (i32.const 0) $double $churning)
    (func $double (type $un) (i32.mul (local.get 0) (i32.const 2)))
    (func $churning (type $un) (call $churn (local.get 0)))

    ;; a list on the heap of WebAssembly's objects, with its head in a local and a node on the operand stack under each call
    (func (export "list") (param $n i32) (result i32) (local $head (ref null $node)) (local $sum i32)
        (loop $more
            (local.set $head (struct.new $node (call $churn (local.get $n)) (local.get $head)))
            (struct.set $node $next (struct.new $node (i32.const 7) (ref.null $node)) (block (result (ref null $node)) (drop (call $churn (i32.const 1))) (local.get $head)))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (loop $walk
            (local.set $sum (i32.add (local.get $sum) (struct.get $node $v (local.get $head))))
            (local.set $head (struct.get $node $next (local.get $head)))
            (br_if $walk (i32.eqz (ref.is_null (local.get $head)))))
        (local.get $sum))

    ;; a number that looks like a reference beside one that is
    (func (export "mixed") (param $x externref) (param $n i32) (result i64) (local $i i64)
        (local.set $i (i64.const 0xfffb000000001000))
        (loop $more
            (local.get $x) (i64.const 0xfff9123456789abc) (drop (call $churn (i32.const 3))) (local.set $i (i64.add (local.get $i))) (drop)
            (if (i32.eqz (call $same (local.get $x) (local.get $x))) (then (unreachable)))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (local.get $i))

    (func (export "table") (param $n i32) (result i32) (local $f (ref null $un)) (local $sum i32)
        (local.set $f (ref.cast (ref $un) (table.get $fs (i32.const 0))))
        (loop $more
            (local.set $sum (i32.add (local.get $sum) (call_ref $un (call $churn (local.get $n)) (local.get $f))))
            (local.set $sum (i32.add (local.get $sum) (call_indirect (type $un) (local.get $n) (i32.const 1))))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (local.get $sum))

    ;; the exception kept for a rethrow while its handler calls out, in frames of their own
    (func $throws (param $x externref) (param $n i32) (result i32)
        (if (i32.eqz (local.get $n)) (then (call $fail (i32.const 5))))
        try (result i32)
            (call $throws (local.get $x) (i32.sub (local.get $n) (i32.const 1)))
        catch $t
            (local.set $x) (drop) (drop (call $churn (i32.const 9))) (throw $t (i32.const 2) (local.get $x))
        catch_all
            (drop (call $churn (i32.const 9))) rethrow 0
        end)
    (func (export "rethrows") (param $x externref) (param $n i32) (result i32)
        try (result i32) (call $throws (local.get $x) (local.get $n)) catch_all (drop (call $churn (i32.const 9))) rethrow 0 end)
    (func (export "throw") (param $x externref) (throw $t (i32.const 1) (local.get $x)))
    (func (export "catches") (param $x externref) (param $n i32) (result i32) (local $e exnref)
        (block $outer (result i32 externref)
            (block $h (result i32 externref exnref)
                (try_table (catch_ref $t $h) (drop (call $throws (local.get $x) (local.get $n))))
                (unreachable))
            (drop (call $churn (i32.const 2)))
            (local.set $e) (local.set $x) (drop)
            (drop (call $churn (i32.const 2)))
            (try_table (catch $t $outer) (throw_ref (local.get $e)))
            (unreachable))
        (local.set $x) (call $same (local.get $x) (local.get $x)) (i32.add))

    ;; into the host and back, with another instance's frames between
    (func (export "deep") (param $n i32) (param $x externref) (result i32)
        (if (result i32) (local.get $n)
            (then (i32.add (call $again (i32.sub (local.get $n) (i32.const 1)) (local.get $x)) (call $same (local.get $x) (local.get $x))))
            (else (call $churn (i32.const 0))))))"#;

/// What a call into WebAssembly holds stays what it is when the host's functions it calls have the heap collected.
#[test]
fn what_a_wasm_call_holds_survives_a_collection_under_it() {
    let module = wasm(REFERENCES);
    // A build without optimizations has frames so large that the stack has no room for more.
    let levels = if cfg!(debug_assertions) { 3 } else { 60 };
    let text = format!(
        "globalThis.out = 'nothing'; try {{ const module = new WebAssembly.Module({module}); const told = {{ name: 'x' }}; let made = [], turns = 0;
        const churn = v => {{ made = []; for (let i = 0; i < 400; i++) made.push({{ i, s: 'n' + i }}); turns++; return v }};
        const instances = []; let thrower = -1;
        const fail = v => {{ if (thrower < 0) throw new RangeError('from the host ' + v); churn(0); instances[thrower].exports.throw(told) }};
        const again = (n, x) => {{ churn(0); return instances[n % 2].exports.deep(n, x) }};
        for (let i = 0; i < 2; i++) instances.push(new WebAssembly.Instance(module, {{ host: {{ churn, fail, again, same: (x, y) => +(x === y && x === told && x.name === 'x') }} }}));
        const e = instances[0].exports, out = [];
        out.push(e.list(2000));
        out.push(e.mixed(told, 2000).toString());
        out.push(e.table(1000));
        for (const n of [1, 40]) {{ try {{ e.rethrows(told, n) }} catch (x) {{ out.push(x.name + ':' + x.message) }} }}
        out.push(e.deep({levels}, told));
        for (thrower of [0, 1]) try {{ out.push(e.catches(told, 30)) }} catch (x) {{ out.push(x.is !== undefined && x.constructor === WebAssembly.Exception) }}
        out.push(turns > 5000);
        globalThis.out = out.join() }} catch (e) {{ globalThis.out = e + e.stack }}"
    );
    for threshold in [64 << 10, 256 << 10, 1 << 20] {
        let platform = DefaultPlatform::default();
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let wasm = j8executor::WebAssembly::from(Builtins);
            let js = set.spawn_with_params(Executor::default(), &wasm, j8framework::CreateParams { collect_threshold: NonZeroUsize::new(threshold), ..j8framework::CreateParams::default() });
            let before = collections(&js);
            let r = run(&js, &text, ScriptKind::Classic);
            assert!(r.is_ok(), "{threshold}: {:?}", r.err());
            assert!(collections(&js) > before + 20, "{threshold}: {}", collections(&js) - before);
            let out = js.eval(&Source { text: "out", file: "out.js" }, ScriptKind::Classic).expect("a string");
            let out = js.enter(|a| a.local(&out).as_string().map(|s| s.as_str().to_owned()));
            let want = format!("2001000,-3902025052144997184,1501500,RangeError:from the host 5,RangeError:from the host 5,{levels},3,true,true");
            assert_eq!(out, Some(want), "{threshold}");
        });
    }
}

#[test]
fn held_wasm_arrays_stop_at_the_limit() {
    let module = wasm(r#"(module (type $a (array (mut i64))) (func (export "make") (result anyref) (array.new_default $a (i32.const 1000))))"#);
    let text = format!("const {{ make }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; (() => {{ const kept = []; for (let i = 0; i < 100_000; i++) kept.push(make()) }})()");
    for jit in [false, true] {
        limited_wasm(jit, None, |js| {
            let r = run(js, &text, ScriptKind::Module);
            assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {:?}", r.as_ref().err());
            assert!(left(js) < LIMIT / 4, "jit {jit}: {}", js.heap_used());
        });
    }
}

/// About 1.5 times the limit of garbage made inside a `valueOf` that `Math.max` calls, which runs with no collection until it returns; the loop after it reaches a safe point.
const GARBAGE_WHILE_COLLECTION_WAITS: &str =
    "Math.max({ valueOf() { for (let i = 0; i < 2500; i++) globalThis.made = new Array(1000).fill(0).length; return 0 } }); for (let i = 0; i < 1e5; i++) globalThis.n = i";

/// The same with small objects, keeping one in 64: the little live data is spread over every block the garbage filled.
const SPREAD_WHILE_COLLECTION_WAITS: &str = "globalThis.keep = []; Math.max({ valueOf() { for (let i = 0; i < 220000; i++) { const o = { a: i, b: i, c: i }; if (i % 64 === 0) keep.push(o) } return 0 } }); for (let i = 0; i < 1e5; i++) globalThis.n = i";

#[test]
fn garbage_made_while_collection_waits_does_not_stop_the_script() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            let r = run(js, GARBAGE_WHILE_COLLECTION_WAITS, ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(js.heap_used() < LIMIT, "jit {jit}: {}", js.heap_used());
        });
    }
}

#[test]
fn live_data_spread_over_garbage_made_while_collection_waits_does_not_stop_the_script() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            let r = run(js, SPREAD_WHILE_COLLECTION_WAITS, ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(js.heap_used() < LIMIT, "jit {jit}: {}", js.heap_used());
        });
    }
}

#[test]
fn live_data_past_the_limit_made_while_collection_waits_stops_the_script() {
    limited(false, None, |js| {
        let r =
            run(js, "globalThis.keep = []; Math.max({ valueOf() { for (let i = 0; i < 2500; i++) keep.push(new Array(1000).fill(0)); return 0 } }); for (;;) globalThis.n = 1", ScriptKind::Classic);
        assert!(matches!(r, Err(Error::Terminated)), "{r:?}");
    });
}
