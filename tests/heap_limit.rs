use std::num::NonZeroUsize;
use std::sync::Arc;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WebAssembly};
use j8framework::{CodeKind, Error, HeapLimitCallback, NativeFn, Scope, ScriptKind, Source, Value};
use j8lockfree::Chain;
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
        let js = set.spawn(executor, &WebAssembly::from(Builtins));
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
    let calls = Arc::new(Chain::default());
    let seen = Arc::clone(&calls);
    let callback: HeapLimitCallback<'static> = Box::new(move |current, initial| {
        seen.push((current, initial));
        if current == initial { current * 2 } else { current }
    });
    limited(false, Some(callback), |js| {
        let r = run(js, "globalThis.keep = []; for (let i = 0; i < 65536; i++) keep.push(new Array(1000).fill(0))", ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
        assert!(js.heap_used() > LIMIT * 2, "it ran on past the first limit: {}", js.heap_used());
    });
    assert_eq!(calls.iter().collect::<Vec<_>>(), [&(LIMIT * 2, LIMIT), &(LIMIT, LIMIT)], "the last call first");
}

fn raising_by_a_little(cap: usize, calls: &Arc<Chain<usize>>) -> HeapLimitCallback<'static> {
    let seen = Arc::clone(calls);
    Box::new(move |current, _initial| {
        seen.push(current);
        if current < cap { current + (1 << 20) } else { current }
    })
}

#[test]
fn the_callback_is_asked_again_while_it_raises_and_the_heap_is_still_over() {
    let big = "globalThis.big = new Array(8 << 20).fill(0); for (let i = 0; i < 1e6; i++) globalThis.n = i";
    let calls = Arc::new(Chain::default());
    limited(false, Some(raising_by_a_little(LIMIT * 8, &calls)), |js| {
        let r = run(js, big, ScriptKind::Module);
        assert!(r.is_ok(), "{:?}", r.err());
    });
    let asked = calls.iter().count();
    assert!(asked > 1, "one jump past the limit asks until the limit holds the heap: asked {asked} times");

    let calls = Arc::new(Chain::default());
    limited(false, Some(raising_by_a_little(LIMIT + (4 << 20), &calls)), |js| {
        let r = run(js, big, ScriptKind::Module);
        assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    });
    assert_eq!(calls.iter().next(), Some(&(LIMIT + (4 << 20))), "the callback saw the call it declined: {calls:?}");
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

/// A function the host calls runs with no slice: it is given thousands of steps at a time. Growing by arrays of a million elements, each a few
/// steps, it would take gigabytes before it looked at the limit again, had the limit to wait for those steps.
const GROW_IN_BIG_STEPS: &str = "globalThis.hoard = () => { const keep = []; for (let i = 0; i < 64; i++) keep.push(new Array(1 << 20).fill(i)); return keep.length }";

/// About 1.5 times the limit of garbage, three arrays of a million elements (some 16 MiB each), in a function the host calls, where nothing is collected
/// until it returns.
const CHURN_IN_BIG_STEPS: &str = "globalThis.churn = () => { let n = 0; for (let i = 0; i < 3; i++) n += new Array(1 << 20).fill(i).length; return n }";

fn host_calls(js: &EventLoop<'_>, name: &str) -> Result<Option<f64>, Error> {
    js.enter(|a| {
        let f = a.get_named(Value::Object(a.context.global), name)?;
        a.call(f, Value::Undefined, &[]).map(Value::as_number)
    })
}

#[test]
fn growing_by_big_arrays_in_a_function_the_host_calls_stops_near_the_limit() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            assert!(run(js, GROW_IN_BIG_STEPS, ScriptKind::Classic).is_ok());
            let r = host_calls(js, "hoard");
            assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {r:?}");
            assert!(js.heap_used() < LIMIT * 3, "jit {jit}: stopped near the limit, not at the end of the loop: {}", js.heap_used());
        });
    }
}

#[test]
fn growing_by_big_arrays_in_a_function_the_host_calls_asks_the_callback_until_it_declines() {
    let calls = Arc::new(Chain::default());
    limited(false, Some(raising_by_a_little(LIMIT * 2, &calls)), |js| {
        assert!(run(js, GROW_IN_BIG_STEPS, ScriptKind::Classic).is_ok());
        let r = host_calls(js, "hoard");
        assert!(matches!(r, Err(Error::Terminated)), "{r:?}");
    });
    assert_eq!(calls.iter().next(), Some(&(LIMIT * 2)), "the callback saw the call it declined: {calls:?}");
}

#[test]
fn garbage_in_big_arrays_in_a_function_the_host_calls_runs_to_the_end() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            assert!(run(js, CHURN_IN_BIG_STEPS, ScriptKind::Classic).is_ok());
            let r = host_calls(js, "churn");
            assert!(matches!(r, Ok(Some(n)) if n == f64::from(3 << 20)), "jit {jit}: garbage under twice the limit, made where nothing is collected, does not stop it: {r:?}");
        });
    }
}

/// Machine code stays when its function is dropped, so there is only so much of it: what is made later runs interpreted, and right.
#[test]
fn compiling_functions_without_end_goes_on_with_the_interpreter() {
    // The code of all of them, a thousand bytes each, does not fit
    const SMALL: usize = LIMIT / 8;
    limited(true, None, |js| {
        js.set_heap_limit(NonZeroUsize::new(SMALL), None);
        let text =
            "globalThis.wrong = 0; for (let i = 0; i < 4000; i++) { const f = new Function('a', 'return ' + 'a+'.repeat(10) + i); for (let k = 0; k < 3; k++) if (f(k) !== 10 * k + i) wrong++; }";
        let r = run(js, text, ScriptKind::Module);
        assert!(r.is_ok(), "{:?}", r.err());
        let wrong = js.eval(&Source { text: "globalThis.wrong", file: "check.js" }, ScriptKind::Classic).expect("the loop stays usable");
        assert_eq!(js.enter(|a| a.local(&wrong).as_number()), Some(0.0));
    });
}

/// Functions a script makes from text stop it at the limit by what their code takes, called or not; those it drops do not.
#[test]
fn making_functions_stops_at_the_limit() {
    let make = |rest: &str| format!("globalThis.made = 0; {{ const keep = []; for (; made < 10000; made++) {{ const f = new Function('a', 'return ' + 'a+'.repeat(500) + made); {rest} }} }}");
    let made = |rest: &str| {
        limited(false, None, |js| {
            let r = run(js, &make(rest), ScriptKind::Module);
            let made = js.eval(&Source { text: "globalThis.made", file: "check.js" }, ScriptKind::Classic).expect("the loop stays usable");
            (r.is_ok(), js.enter(|a| a.local(&made).as_number()).expect("a count"))
        })
    };
    // The text of one is a thousand bytes, and its instructions four thousand
    let (went_on, kept) = made("keep.push(f);");
    assert!(!went_on && kept < 7_000.0, "{kept} functions in 32 MiB");
    let (went_on, called) = made("f(1); keep.push(f);");
    assert!(!went_on && called < kept / 2.0, "{called} functions that were called, {kept} that were not");
    assert_eq!(made("f(1);"), (true, 10_000.0), "functions that are dropped");
}

// The scripts from here on are classic ones: a module of a name runs once.

/// The bytes of a module as JavaScript.
fn wasm(wat: &str) -> String {
    let buf = wast::parser::ParseBuffer::new(wat).expect("lexes");
    let bytes = wast::parser::parse::<wast::Wat>(&buf).expect("parses").encode().expect("encodes");
    format!("new Uint8Array({bytes:?})")
}

/// A memory grown page by page towards 512 MiB until that is refused, by JavaScript and by its own module; `held` or left behind. `globalThis.pages` is how far it got.
fn growing_memories(held: bool) -> [String; 2] {
    let module = wasm(
        r#"(module (memory (export "m") 1)
            (func (export "fill") (result i32)
                (loop $more (if (i32.ne (memory.grow (i32.const 1)) (i32.const -1)) (then (br_if $more (i32.lt_u (memory.size) (i32.const 8192))))))
                (memory.size)))"#,
    );
    let keep = if held { "globalThis.held = made;" } else { "" };
    [
        format!(
            "(() => {{ const made = new WebAssembly.Memory({{ initial: 1 }}); {keep} let n = 1; try {{ while (n < 8192) {{ made.grow(1); n++; }} }} catch (e) {{ if (!(e instanceof RangeError)) throw e; }} globalThis.pages = n; }})()"
        ),
        format!("(() => {{ const made = new WebAssembly.Instance(new WebAssembly.Module({module})); {keep} globalThis.pages = made.exports.fill(); }})()"),
    ]
}

fn pages(js: &EventLoop<'_>) -> f64 {
    let v = js.eval(&Source { text: "pages", file: "check.js" }, ScriptKind::Classic).expect("the script ran to its end");
    js.enter(|a| a.local(&v).as_number().expect("a number"))
}

#[test]
fn wasm_memory_grows_to_the_limit_and_no_further() {
    for jit in [false, true] {
        for text in growing_memories(true) {
            limited(jit, None, |js| {
                let r = run(js, &text, ScriptKind::Classic);
                assert!(r.is_ok(), "jit {jit}: {:?}: {text}", r.err());
                let grown = pages(js) * 65536.0;
                assert!((f64::from(u32::try_from(LIMIT).unwrap()) * 0.75..=f64::from(u32::try_from(LIMIT).unwrap())).contains(&grown), "jit {jit}: it got to {grown} bytes: {text}");
                assert!(js.heap_used() <= LIMIT + LIMIT / 8, "jit {jit}: {}: {text}", js.heap_used());
            });
        }
    }
}

#[test]
fn wasm_memory_left_behind_is_collected() {
    for jit in [false, true] {
        for text in growing_memories(false) {
            limited(jit, None, |js| {
                for _ in 0..4 {
                    let r = run(js, &text, ScriptKind::Classic);
                    assert!(r.is_ok(), "jit {jit}: {:?}: {text}", r.err());
                    assert!(pages(js) >= 256.0, "jit {jit}: there is room again: {}: {text}", pages(js));
                }
                js.reclaimer().collect(|| ());
                assert!(run(js, "0", ScriptKind::Classic).is_ok());
                assert!(js.heap_used() < LIMIT / 8, "jit {jit}: the memories are gone: {}: {text}", js.heap_used());
            });
        }
    }
}

#[test]
fn garbage_memories_are_collected_before_the_limit_stops_them() {
    let module = wasm("(module (memory 64))");
    let text =
        format!("for (let i = 0; i < 100; i++) new WebAssembly.Memory({{ initial: 64 }}); {{ const m = new WebAssembly.Module({module}); for (let i = 0; i < 100; i++) new WebAssembly.Instance(m) }}");
    for jit in [false, true] {
        limited(jit, None, |js| {
            let r = run(js, &text, ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
        });
    }
}

fn churn(array: &str, n: u32) -> String {
    let module = wasm(&format!(
        r#"(module (type $s (struct (field i64))) (type $a (array (mut i64)))
            (func (export "churn") (param $n i32)
                (loop $more (drop {array}) (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))"#
    ));
    format!("new WebAssembly.Instance(new WebAssembly.Module({module})).exports.churn({n})")
}

/// Nothing is collected inside a call into WebAssembly, so what it makes and drops counts: past twice the limit small objects stop it, and a large one is refused.
#[test]
fn garbage_made_in_one_long_wasm_call_is_bounded() {
    for (made, enough, too_many) in [("(struct.new $s (i64.const 1))", 100_000, 10_000_000), ("(array.new_default $a (i32.const 100000))", 30, 2_000)] {
        for jit in [false, true] {
            limited(jit, None, |js| {
                assert!(run(js, &churn(made, enough), ScriptKind::Classic).is_ok(), "jit {jit}: {made}: less than the limit");
                let r = run(js, &format!("try {{ {} }} catch (e) {{ globalThis.said = e.name + ': ' + e.message }}", churn(made, too_many)), ScriptKind::Classic);
                if made.starts_with("(struct") {
                    assert!(matches!(r, Err(Error::Terminated)), "jit {jit}: {:?}", r.as_ref().err());
                } else {
                    assert!(r.is_ok(), "jit {jit}: {:?}", r.as_ref().err());
                    assert!(run(js, "if (said !== 'RuntimeError: no memory for an object') throw said", ScriptKind::Classic).is_ok(), "jit {jit}: a trap that can be caught");
                }
                assert!(run(js, "0", ScriptKind::Classic).is_ok(), "jit {jit}: the loop stays usable");
                assert!(js.heap_used() < LIMIT, "jit {jit}: {made}: what it left behind is collected: {}", js.heap_used());
            });
        }
    }
}

/// What the heap uses once all that nothing holds is gone.
fn settled(js: &EventLoop<'_>) -> usize {
    js.reclaimer().collect(|| ());
    assert!(run(js, "0", ScriptKind::Classic).is_ok());
    js.heap_used()
}

/// What a WebAssembly array holds is in what the heap uses, until it dies; one there can be no memory for is a trap, not the end of the process.
#[test]
fn wasm_arrays_count() {
    const ELEMENTS: usize = 1_000_000;
    let module = wasm(
        r#"(module (type $a (array (mut i64))) (type $r (array (mut anyref))) (type $v (array (mut v128))) (global $held (mut anyref) (ref.null any))
            (func (export "words") (param i32) (global.set $held (array.new $a (i64.const 7) (local.get 0))))
            (func (export "refs") (param i32) (global.set $held (array.new_default $r (local.get 0))))
            (func (export "vectors") (param i32) (global.set $held (array.new_default $v (local.get 0)))))"#,
    );
    for jit in [false, true] {
        limited(jit, None, |js| {
            let setup = format!("globalThis.made = new WebAssembly.Instance(new WebAssembly.Module({module})).exports");
            assert!(run(js, &setup, ScriptKind::Classic).is_ok());
            for (make, each) in [("words", 8), ("refs", 16), ("vectors", 16)] {
                assert!(run(js, "made.words(0)", ScriptKind::Classic).is_ok());
                let before = settled(js);
                assert!(run(js, &format!("made.{make}({ELEMENTS})"), ScriptKind::Classic).is_ok(), "jit {jit}: {make}");
                let held = settled(js) - before;
                assert!((ELEMENTS * each..ELEMENTS * each + 100_000).contains(&held), "jit {jit}: {make}: {held}");
                for n in ["4294967295", "2147483648", "536870912"] {
                    let r = run(js, &format!("{{ let said = ''; try {{ made.{make}({n}) }} catch (e) {{ said = e.name }} if (said !== 'RuntimeError') throw said }}"), ScriptKind::Classic);
                    assert!(r.is_ok(), "jit {jit}: {make} {n}: {:?}", r.err());
                }
            }
        });
    }
}

/// So are the entries of a table, however it came to have them.
#[test]
fn wasm_tables_count() {
    const ELEMENTS: usize = 1_000_000;
    let module = wasm(&format!("(module (table {ELEMENTS} funcref))"));
    for jit in [false, true] {
        limited(jit, None, |js| {
            assert!(run(js, &format!("globalThis.tabled = new WebAssembly.Module({module}); globalThis.held = null"), ScriptKind::Classic).is_ok());
            let before = settled(js);
            for make in [
                format!("held = new WebAssembly.Table({{ element: 'anyfunc', initial: {ELEMENTS} }})"),
                format!("held = new WebAssembly.Table({{ element: 'anyfunc', initial: 1 }}); held.grow({ELEMENTS} - 1)"),
                "held = new WebAssembly.Instance(tabled)".into(),
            ] {
                assert!(run(js, &make, ScriptKind::Classic).is_ok(), "jit {jit}: {make}");
                let held = settled(js) - before;
                assert!((ELEMENTS * 16..ELEMENTS * 16 + 200_000).contains(&held), "jit {jit}: {make}: {held}");
                assert!(run(js, "held = null", ScriptKind::Classic).is_ok());
                assert!(settled(js) < before + 200_000, "jit {jit}: {make}: it is given back");
            }
            let kept = format!("{{ const kept = []; for (let i = 0; i < 20; i++) kept.push(new WebAssembly.Table({{ element: 'anyfunc', initial: {ELEMENTS} }})) }}");
            assert!(matches!(run(js, &kept, ScriptKind::Classic), Err(Error::Terminated)), "jit {jit}: like arrays, more than the limit stops the script");
            assert!(settled(js) < before + 200_000, "jit {jit}: {}", js.heap_used());
        });
    }
}

/// A table that grows is copied, and nothing is collected inside a call into WebAssembly: `table.grow` gives -1 once the copies reach twice the limit, and what they held is room again.
#[test]
fn tables_grown_in_one_long_wasm_call_are_refused_at_the_limit() {
    let module = wasm(
        r#"(module (table $t 1 10000000 funcref)
            (func (export "grow") (result i32)
                (loop $more (br_if $more (i32.ne (table.grow $t (ref.null func) (i32.const 10000)) (i32.const -1))))
                (table.size $t)))"#,
    );
    for jit in [false, true] {
        limited(jit, None, |js| {
            let text = format!("globalThis.pages = new WebAssembly.Instance(new WebAssembly.Module({module})).exports.grow()");
            for _ in 0..3 {
                let r = run(js, &text, ScriptKind::Classic);
                assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
                let bytes = pages(js) * 16.0;
                let limit = f64::from(u32::try_from(LIMIT).unwrap());
                assert!((limit / 16.0..=limit).contains(&bytes), "jit {jit}: it got to {bytes} bytes");
                assert!(settled(js) < LIMIT / 4, "jit {jit}: what it left behind is collected: {}", js.heap_used());
            }
        });
    }
}

fn outside(js: &EventLoop<'_>) -> usize {
    settled(js);
    js.enter(|a| a.mc.gc_scope().external())
}

/// A compiled module counts as a buffer does until nothing uses it, so making them over and over does not take memory without end.
#[test]
fn compiled_modules_count() {
    let functions = "(func (param i32) (result i32) (i32.add (local.get 0) (i32.const 1)) (i32.mul (i32.const 3)))".repeat(20_000);
    let module = wasm(&format!("(module {functions})"));
    limited(false, None, |js| {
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
        assert!(outside(js) < LIMIT / 2, "{}", outside(js));
    });
}

/// A table that functions are added to one by one is not copied for each of them, which would take all the time there is to collect what that leaves.
#[test]
fn a_table_grows_in_few_steps() {
    limited(false, None, |js| {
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
    limited(false, None, |js| {
        assert!(run(js, &format!("globalThis.bytes = {module};"), ScriptKind::Classic).is_ok());
        let heap = settled(js) + (1 << 20);
        js.set_heap_limit(NonZeroUsize::new(heap), None);
        for (room, fits) in [(LIMIT, true), (1 << 20, false)] {
            js.set_heap_room(Some(Box::new(move |granted, want| if want <= room { want } else { granted })));
            let r = run(js, "new WebAssembly.Module(bytes);", ScriptKind::Classic);
            assert_eq!(r.is_ok(), fits, "{room}: {:?}", r.err());
            settled(js);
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
    limited(false, None, |js| {
        assert!(run(js, &format!("globalThis.bytes = {types}; globalThis.made = new WebAssembly.Module(bytes);"), ScriptKind::Classic).is_ok());
        let (with, code) = (settled(js), outside(js));
        assert!(run(js, "new WebAssembly.Instance(made); globalThis.one = new WebAssembly.Instance(made)", ScriptKind::Classic).is_ok());
        let instance = settled(js) - with;
        assert!((800_000..1_000_000).contains(&instance), "{instance}");
        assert!(run(js, "globalThis.made = globalThis.one = null;", ScriptKind::Classic).is_ok());
        let without = outside(js);
        assert!(code > without + 200_000 * 40, "{code} and {without}");
    });
    for tried in
        ["new WebAssembly.Module(distinct(i))", "WebAssembly.validate(distinct(i))", "new WebAssembly.Tag({ parameters: Array.from({ length: 1000 }, (_, k) => i >> k % 13 & 1 ? 'i32' : 'i64') })"]
    {
        limited(false, None, |js| {
            let text = format!(
                "{distinct} globalThis.refused = 0; for (let i = 0; i < 8000 && refused < 20; i++) {{ try {{ {tried} }} catch (e) {{ if (!(e instanceof RangeError)) throw e; refused++ }} }} if (refused < 20) throw 'none refused'"
            );
            let r = run(js, &text, ScriptKind::Classic);
            assert!(matches!(r, Ok(()) | Err(Error::Terminated)), "{tried}: {:?}", r.err());
            assert!(js.heap_used() < 2 * LIMIT + LIMIT / 4, "{tried}: the types of what is gone stay, up to the limit: {}", js.heap_used());
        });
    }
}

/// Structures of 4000 bytes, one after another without a loop or a call where a guest would be stopped: they exceed twice the limit by 1 MiB at most, and may come as near to it.
#[test]
fn small_wasm_objects_exceed_the_limit_by_a_known_amount() {
    const MIB: usize = 1 << 20;
    const EACH: usize = 4000;
    let made = |bytes: usize| {
        let module = wasm(&format!(r#"(module (type $s (struct {})) (func (export "f") {}))"#, "(field i64)".repeat(EACH / 8), "(drop (struct.new_default $s))".repeat(bytes / EACH)));
        format!("new WebAssembly.Instance(new WebAssembly.Module({module})).exports.f()")
    };
    // Beside the fields there are the header of each and what the realm holds. Interpreted only: compiled code makes them with the same function, and compiling as many in a row takes minutes
    let (within, beyond) = (made(2 * LIMIT - 4 * MIB), made(2 * LIMIT + MIB));
    limited(false, None, |js| {
        let r = run(js, &within, ScriptKind::Classic);
        assert!(r.is_ok(), "{:?}", r.err());
        assert!(matches!(run(js, &beyond, ScriptKind::Classic), Err(Error::Terminated)));
        assert!(run(js, "0", ScriptKind::Classic).is_ok(), "the loop stays usable");
        assert!(js.heap_used() < LIMIT, "{}", js.heap_used());
    });
}

/// Whether there is a limit or not, an array longer than there can be is a trap.
#[test]
fn a_wasm_array_too_long_is_a_trap_without_a_limit() {
    let module = wasm(
        r#"(module (type $a (array (mut i8))) (type $r (array (mut anyref))) (type $v (array (mut v128)))
            (func (export "bytes") (param i32) (drop (array.new_default $a (local.get 0))))
            (func (export "refs") (param i32) (drop (array.new $r (ref.null any) (local.get 0))))
            (func (export "vectors") (param i32) (drop (array.new_default $v (local.get 0)))))"#,
    );
    let text = format!(
        "{{ const e = new WebAssembly.Instance(new WebAssembly.Module({module})).exports;
            for (const f of [e.bytes, e.refs, e.vectors]) for (const n of [2 ** 32 - 1, 2 ** 31, 2 ** 28, 2 ** 27 + 1]) {{
                let said = ''; try {{ f(n) }} catch (e) {{ said = e.name + ': ' + e.message }}
                if (said !== 'RuntimeError: no memory for an object') throw n + said;
            }}
            e.bytes(1000); e.refs(1000); e.vectors(1000) }}"
    );
    for jit in [false, true] {
        limited(jit, None, |js| {
            js.set_heap_limit(None, None);
            let r = run(js, &text, ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
        });
    }
}

/// Fields follow their object as words: those of 16 bytes among others keep their value, wherever they come and whatever is made and collected meanwhile.
#[test]
fn vectors_in_wasm_objects_stay_what_they_are() {
    let module = wasm(
        r#"(module (type $s (struct (field $a i32) (field $v (mut v128)) (field $r (mut anyref)) (field $b i64) (field $w (mut v128)) (field $c i8)))
                (type $l (array (mut v128))) (global $s (mut (ref null $s)) (ref.null $s)) (global $l (mut (ref null $l)) (ref.null $l))
            (func (export "make") (param $n i64)
                (global.set $l (array.new $l (i64x2.splat (local.get $n)) (i32.const 5)))
                (global.set $s (struct.new $s (i32.const 7) (i64x2.splat (local.get $n)) (global.get $l) (i64.const -9) (i64x2.replace_lane 1 (i64x2.splat (local.get $n)) (i64.const 11)) (i32.const 200)))
                (array.set $l (global.get $l) (i32.const 3) (struct.get $s $w (global.get $s))))
            (func (export "read") (param $n i64) (result i32)
                (i32.and (i32.and (i32.and
                    (i64x2.all_true (i64x2.eq (struct.get $s $v (global.get $s)) (i64x2.splat (local.get $n))))
                    (i64x2.all_true (i64x2.eq (array.get $l (ref.cast (ref $l) (struct.get $s $r (global.get $s))) (i32.const 3)) (struct.get $s $w (global.get $s)))))
                    (i32.and (i64.eq (i64x2.extract_lane 1 (struct.get $s $w (global.get $s))) (i64.const 11)) (i64.eq (struct.get $s $b (global.get $s)) (i64.const -9))))
                    (i32.and (i32.eq (struct.get $s $a (global.get $s)) (i32.const 7)) (i32.eq (struct.get_u $s $c (global.get $s)) (i32.const 200))))))"#,
    );
    for jit in [false, true] {
        limited(jit, None, |js| {
            assert!(run(js, &format!("globalThis.e = new WebAssembly.Instance(new WebAssembly.Module({module})).exports"), ScriptKind::Classic).is_ok());
            for n in 1..20 {
                assert!(run(js, &format!("e.make({n}n)"), ScriptKind::Classic).is_ok());
                js.reclaimer().collect(|| ());
                let r = run(js, &format!("{{ let k = []; for (let i = 0; i < 2000; i++) k.push({{ i }}); if (e.read({n}n) !== 1) throw {n} }}"), ScriptKind::Classic);
                assert!(r.is_ok(), "jit {jit}: {n}: {:?}", r.err());
            }
        });
    }
}

/// `makeRealm()`: the global object of a new realm.
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn make_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(a.create_realm(&Builtins).global.into())
}

/// `forgetRealm(f)`: the isolate stops holding the realm of `f`.
fn forget_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let realm = a.function_realm(args[0].as_object().expect("a function"))?;
    a.forget_realm(realm);
    Ok(Value::Undefined)
}

#[test]
fn forgotten_realms_are_collected_before_the_limit_stops_the_page() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            js.enter(|a| {
                for (name, f) in [("makeRealm", make_realm as NativeFn), ("forgetRealm", forget_realm)] {
                    let native = a.context.native(a.mc, f);
                    a.set_named(a.context.global.into(), name, native.into())?;
                }
                Ok::<_, Error>(())
            })
            .expect("installed");
            // 4 MB in the global object of each: 400 MB in all
            let text = "for (let i = 0; i < 100; i++) { const w = makeRealm(); const fill = new w.Function('globalThis.keep = []; for (let i = 0; i < 4000; i++) keep.push(new Array(128).fill(i))'); fill(); forgetRealm(fill) }";
            let r = run(js, text, ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(js.heap_used() < LIMIT, "jit {jit}: {}", js.heap_used());
        });
    }
}

/// Nothing but objects is made here, so only the entry that makes them can ask for the poll that finds the heap over its limit.
#[test]
fn small_objects_alone_stop_at_the_limit_compiled() {
    stops("(function () { let keep = null; for (let i = 0; i < 40000000; i++) keep = { next: keep }; return keep })()", true);
}

#[test]
fn small_objects_that_die_do_not_reach_the_limit() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            let r = run(js, "(function () { const h = { f: null }; for (let i = 0; i < 2000000; i++) h.f = { v: i }; globalThis.last = h.f.v })()", ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            let last = js.eval(&Source { text: "last", file: "check.js" }, ScriptKind::Classic).expect("the loop stored its result");
            assert_eq!(js.enter(|a| a.local(&last).as_number()), Some(1_999_999.0), "jit {jit}");
        });
    }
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
    ("toJSON", "JSON.stringify({ a: { toJSON() { return churn(1) } } })"),
    ("a replacer", "JSON.stringify([1], (k, v) => churn(v))"),
    ("a getter JSON.stringify reads", "JSON.stringify({ get a() { return churn(1) } })"),
    ("a template", "`${{ toString() { return churn('a') } }}`"),
    ("an operand", "1 + { valueOf() { return churn(1) } }"),
    ("a compared object", "1 < { valueOf() { return churn(1) } }"),
    ("an operand's Symbol.toPrimitive", "-{ [Symbol.toPrimitive]() { return churn(1) } }"),
    ("an object as a key", "({})[{ toString() { return churn('a') } }]"),
    ("String", "String({ toString() { return churn('a') } })"),
    ("Number", "Number({ valueOf() { return churn(1) } })"),
    ("join", "[{ toString() { return churn('a') } }].join()"),
    ("a list in a template", "`${[{ toString() { return churn('a') } }]}`"),
    ("instanceof", "1 instanceof { [Symbol.hasInstance]() { return churn(true) } }"),
    ("Reflect.construct", "Reflect.construct(function () { churn() }, [])"),
    ("JSON.stringify toJSON", "JSON.stringify({ toJSON() { return churn(1) } })"),
    ("JSON.stringify toJSON within", "JSON.stringify([{ a: { toJSON() { return churn(1) } } }])"),
    ("JSON.stringify replacer", "JSON.stringify([1], (k, v) => churn(v))"),
    ("JSON.stringify getter", "JSON.stringify({ get a() { return churn(1) } })"),
    ("JSON.stringify toString", "JSON.stringify(Object.assign(new String('a'), { toString() { return churn('b') } }))"),
    ("filter", "[1].filter(() => churn())"),
    ("some", "[1].some(() => churn())"),
    ("every", "[1].every(() => churn(true))"),
    ("findIndex", "[1].findIndex(() => churn())"),
    ("findLast", "[1].findLast(() => churn())"),
    ("toSorted", "[2, 1].toSorted((a, b) => churn(a - b))"),
    ("a typed array's map", "new Uint8Array(1).map(() => churn(1))"),
    ("a typed array's sort", "new Uint8Array(2).sort(() => churn(1))"),
    ("a typed array's forEach", "new Uint8Array(1).forEach(() => churn(1))"),
    ("a typed array from", "Uint8Array.from([1], () => churn(1))"),
    ("Object.groupBy", "Object.groupBy([1], () => churn('a'))"),
    ("Map.groupBy", "Map.groupBy([1], () => churn('a'))"),
    ("getOrInsertComputed", "new Map().getOrInsertComputed(1, () => churn(1))"),
    ("valueOf in a sum", "({ valueOf() { return churn(1) } }) + 1"),
    ("valueOf in a product", "({ valueOf() { return churn(1) } }) * 2"),
    ("valueOf compared", "({ valueOf() { return churn(1) } }) < 2"),
    ("valueOf equal", "({ valueOf() { return churn(1) } }) == 1"),
    ("valueOf negated", "-({ valueOf() { return churn(1) } })"),
    ("valueOf incremented", "let x = { valueOf() { return churn(1) } }; x++"),
    ("toString in a template", "`${{ toString() { return churn('a') } }}`"),
    ("toPrimitive", "({ [Symbol.toPrimitive]() { return churn(1) } }) + 1"),
    ("toString of a key", "({})[{ toString() { return churn('a') } }]"),
    ("toString of an own key", "({ [{ toString() { return churn('a') } }]: 1 })"),
    ("toString in in", "({ toString() { return churn('a') } }) in {}"),
    ("parseInt", "parseInt({ toString() { return churn('1') } })"),
    ("Math.max", "Math.max({ valueOf() { return churn(1) } })"),
    ("slice of a string", "'abc'.slice({ valueOf() { return churn(1) } })"),
    ("indexOf a text", "'abc'.indexOf({ toString() { return churn('a') } })"),
    ("concat of texts", "'abc'.concat({ toString() { return churn('a') } })"),
    ("toString of an array", "String([{ toString() { return churn('a') } }])"),
    ("toLocaleString", "[{ toLocaleString() { return churn('a') } }].toLocaleString()"),
    ("slice of an array", "[1, 2].slice({ valueOf() { return churn(1) } })"),
    ("fill", "[1, 2].fill(0, { valueOf() { return churn(1) } })"),
    ("new Date", "new Date({ valueOf() { return churn(1) } })"),
    ("new Uint8Array of an iterator", "new Uint8Array({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("new Map of an iterator", "new Map({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("new Set of an iterator", "new Set({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("new WeakSet of an iterator", "new WeakSet({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("Object.fromEntries", "Object.fromEntries({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("Promise.all", "Promise.all({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("Promise.race", "Promise.race({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("Array.from an iterator", "Array.from({ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("a spread", "[...{ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) }]"),
    ("a spread in a call", "((...a) => a)(...{ [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) })"),
    ("a pattern", "const [a] = { [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) }"),
    ("return of an iterator", "const [a] = { [Symbol.iterator]: () => ({ next: () => ({ done: false }), return: () => churn({}) }) }"),
    ("yield*", "function* g() { yield* { [Symbol.iterator]: () => ({ next: () => churn({ done: true }) }) } } [...g()]"),
    ("for await", "(async () => { for await (const x of { [Symbol.asyncIterator]: () => ({ next: () => churn({ done: true }) }) }); })()"),
    ("a thenable", "Promise.resolve({ then(f) { churn(); f() } })"),
    ("await a thenable", "(async () => { await { then(f) { churn(); f() } } })()"),
    ("Object.assign", "Object.assign({}, { get a() { return churn(1) } })"),
    ("Object.assign to a setter", "Object.assign({ set a(v) { churn(1) } }, { a: 1 })"),
    ("a spread object", "({ ...{ get a() { return churn(1) } } })"),
    ("a rest pattern", "const { b, ...r } = { get a() { return churn(1) } }"),
    ("Object.entries", "Object.entries({ get a() { return churn(1) } })"),
    ("Object.values", "Object.values({ get a() { return churn(1) } })"),
    ("Reflect.get", "Reflect.get({ get a() { return churn(1) } }, 'a')"),
    ("Reflect.set", "Reflect.set({ set a(v) { churn(1) } }, 'a', 1)"),
    ("has trap", "'a' in new Proxy({}, { has() { return churn(true) } })"),
    ("deleteProperty trap", "delete new Proxy({}, { deleteProperty() { return churn(true) } }).a"),
    ("ownKeys trap", "Object.keys(new Proxy({}, { ownKeys() { return churn([]) } }))"),
    ("ownKeys trap in for-in", "for (const k in new Proxy({}, { ownKeys() { return churn([]) } }));"),
    ("getOwnPropertyDescriptor trap", "Object.getOwnPropertyDescriptor(new Proxy({}, { getOwnPropertyDescriptor() { return churn(undefined) } }), 'a')"),
    ("defineProperty trap", "Object.defineProperty(new Proxy({}, { defineProperty() { return churn(true) } }), 'a', { value: 1, configurable: true })"),
    ("getPrototypeOf trap", "Object.getPrototypeOf(new Proxy({}, { getPrototypeOf() { return churn(null) } }))"),
    ("setPrototypeOf trap", "Object.setPrototypeOf(new Proxy({}, { setPrototypeOf() { return churn(true) } }), null)"),
    ("isExtensible trap", "Object.isExtensible(new Proxy({}, { isExtensible() { return churn(true) } }))"),
    ("preventExtensions trap", "Object.preventExtensions(new Proxy({}, { preventExtensions(t) { Object.preventExtensions(t); return churn(true) } }))"),
    ("a trap through a prototype", "Object.create(new Proxy({}, { get() { return churn(1) } })).a"),
    ("Symbol.replace", "'a'.replace({ [Symbol.replace]() { return churn('b') } }, 'c')"),
    ("Symbol.split", "'a'.split({ [Symbol.split]() { return churn([]) } })"),
    ("Symbol.match", "'a'.match({ [Symbol.match]() { return churn(null) } })"),
    ("replaceAll text", "'aa'.replaceAll('a', () => churn('b'))"),
    ("a class's field", "new (class { a = churn(1) })()"),
    ("a static block", "class A { static { churn() } }"),
    ("a computed class key", "class A { [(churn(), 'a')]() {} }"),
    ("an iterator's map", "[1].values().map(() => churn(1)).toArray()"),
    ("an iterator's filter", "[1].values().filter(() => churn(true)).toArray()"),
    ("an iterator's forEach", "[1].values().forEach(() => churn(1))"),
    ("an iterator's reduce", "[1, 2].values().reduce(() => churn(1))"),
    ("an iterator's some", "[1].values().some(() => churn(true))"),
    ("an iterator's find", "[1].values().find(() => churn(true))"),
    ("an iterator's flatMap", "[1].values().flatMap(() => churn([])).toArray()"),
    ("a tagged template", "((s) => churn(1))`a`"),
    ("a getter of the global", "Object.defineProperty(globalThis, 'zq', { get() { return churn(1) }, configurable: true }); zq"),
    ("a stack's disposer", "const s = new DisposableStack(); s.defer(() => churn()); s.dispose()"),
    ("a disposer", "{ using x = { [Symbol.dispose]() { churn() } } }"),
    ("a sort's toString", "[{ toString() { return churn('a') } }, 'b'].sort()"),
    ("includes", "[1].includes(1, { valueOf() { return churn(0) } })"),
    ("a typed array's set", "new Uint8Array(1).set([{ valueOf() { return churn(1) } }])"),
    ("a typed array's element", "new Uint8Array(1)[0] = { valueOf() { return churn(1) } }"),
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

/// What builtins make of what their callbacks give, as V8 has it, when the heap is collected inside them and moves what the builtins hold.
#[test]
fn builtins_go_on_after_a_collection_in_their_callbacks() {
    for jit in [false, true] {
        limited(jit, None, |js| {
            let before = collections(js);
            let r = run(js, include_str!("collected_callbacks.js"), ScriptKind::Classic);
            assert!(r.is_ok(), "jit {jit}: {:?}", r.err());
            assert!(collections(js) - before > 20, "jit {jit}: {} collections", collections(js) - before);
            let told = js.eval(&Source { text: "told", file: "check.js" }, ScriptKind::Classic).expect("the script ran to its end");
            let told = js.enter(|a| a.local(&told).as_string().map(|s| String::from(&**s))).expect("a text");
            for (got, want) in told.lines().zip(include_str!("collected_callbacks.expected").lines()) {
                assert_eq!(got, want, "jit {jit}");
            }
            assert_eq!(told.lines().count(), include_str!("collected_callbacks.expected").lines().count());
        });
    }
}
