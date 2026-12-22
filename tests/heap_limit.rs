use std::num::NonZeroUsize;
use std::sync::Arc;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{CodeKind, Error, HeapLimitCallback, ScriptKind, Source, Value};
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

/// About 1.5 times the limit of garbage made inside a sort comparator, which runs with no collection until it returns; the loop after it reaches a safe point.
const GARBAGE_WHILE_COLLECTION_WAITS: &str =
    "[2, 1].sort(() => { for (let i = 0; i < 2500; i++) globalThis.made = new Array(1000).fill(0).length; return 0 }); for (let i = 0; i < 1e5; i++) globalThis.n = i";

/// The same with small objects, keeping one in 64: the little live data is spread over every block the garbage filled.
const SPREAD_WHILE_COLLECTION_WAITS: &str = "globalThis.keep = []; [2, 1].sort(() => { for (let i = 0; i < 220000; i++) { const o = { a: i, b: i, c: i }; if (i % 64 === 0) keep.push(o) } return 0 }); for (let i = 0; i < 1e5; i++) globalThis.n = i";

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
        let r = run(js, "globalThis.keep = []; [2, 1].sort(() => { for (let i = 0; i < 2500; i++) keep.push(new Array(1000).fill(0)); return 0 }); for (;;) globalThis.n = 1", ScriptKind::Classic);
        assert!(matches!(r, Err(Error::Terminated)), "{r:?}");
    });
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
