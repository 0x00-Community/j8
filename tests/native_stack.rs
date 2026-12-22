use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{CreateParams, Isolate, ScriptKind, Source};
use j8platform::DefaultPlatform;

const THREAD_STACK: usize = 2 << 20;

const DEEP: &str = "var deep = []; for (var i = 0; i < 100000; i++) deep = [deep];";

const CASES: &[(&str, &str)] = &[
    ("try { String(deep); 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("try { JSON.stringify(deep); 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("try { JSON.parse('['.repeat(100000) + ']'.repeat(100000)); 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("try { deep.flat(Infinity); 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("var p = new Proxy({}, { get: (t, k, r) => r[k] }); try { p.x; 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("var o = { toString() { return String(o); } }; try { String(o); 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
    ("var q = {}; for (var i = 0; i < 100000; i++) q = new Proxy(q, {}); try { q.x; 'returned'; } catch (e) { e instanceof RangeError ? 'range' : 'other'; }", "range"),
];

const SMALL_STACK: usize = 64 << 10;

fn eval(text: &str, jit: bool) -> String {
    eval_with(text, jit, CreateParams::default())
}

fn eval_with(text: &str, _jit: bool, params: CreateParams) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, params);
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let text = format!("{DEEP}\n{text}");
    let result = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "native_stack.js" }).expect("the script runs");
    isolate.enter(&cx, &executor, |a| {
        let v = a.local(&result);
        String::from(&**a.to_string(v).expect("ToString"))
    })
}

#[test]
fn native_recursion_ends_in_a_range_error_on_a_two_mib_thread() {
    let ran = std::thread::Builder::new()
        .stack_size(THREAD_STACK)
        .spawn(|| {
            let mut bad = Vec::new();
            for jit in [false, true] {
                for (text, want) in CASES {
                    let got = eval(text, jit);
                    if got != *want {
                        bad.push(format!("{} {text}: {got} (want {want})", if jit { "jit" } else { "interpreter" }));
                    }
                }
            }
            bad
        })
        .expect("a thread with 2 MiB of stack")
        .join();
    let bad = ran.expect("the thread finishes without overflowing its stack");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn a_smaller_stack_size_ends_native_recursion_sooner() {
    let depth = if cfg!(debug_assertions) { 100 } else { 500 };
    let text = format!("var d = []; for (var i = 0; i < {depth}; i++) d = [d]; try {{ JSON.stringify(d); 'returned'; }} catch (e) {{ e instanceof RangeError ? 'range' : 'other'; }}");
    assert_eq!(eval_with(&text, false, CreateParams::default()), "returned");
    assert_eq!(eval_with(&text, false, CreateParams { stack_size: std::num::NonZeroUsize::new(SMALL_STACK), ..CreateParams::default() }), "range");
}

/// How deep natives that call back nest before a RangeError: a `map` in a `map`, a getter that reads a getter, `toString` in `toString`, proxies.
const NESTED: &[(&str, &str)] = &[
    ("map", "let d = 0; const f = () => { d++; return [1].map(f) }; try { f() } catch (e) { if (!(e instanceof RangeError)) d = -1 } d"),
    ("sort", "let d = 0; const f = () => { d++; [2, 1].sort(f); return 0 }; try { f() } catch (e) { if (!(e instanceof RangeError)) d = -1 } d"),
    ("getter", "let d = 0; const o = { get x() { d++; return this.x } }; try { o.x } catch (e) { if (!(e instanceof RangeError)) d = -1 } d"),
    ("toString", "let d = 0; const o = { toString() { d++; return String(o) } }; try { String(o) } catch (e) { if (!(e instanceof RangeError)) d = -1 } d"),
    ("proxy", "let d = 0; const p = new Proxy({}, { get: (t, k, r) => { d++; return r[k] } }); try { p.x } catch (e) { if (!(e instanceof RangeError)) d = -1 } d"),
];

fn depths(stack: Option<usize>, params: Option<usize>) -> Vec<(&'static str, f64)> {
    let platform = DefaultPlatform::default();
    let one = std::num::NonZeroUsize::MIN;
    let size = |n: usize| std::num::NonZeroUsize::new(n).expect("a size");
    let run = |set: &EventLoopSet<'_, '_>| {
        let js = set.spawn_with_params(Executor::default(), &Builtins, CreateParams { stack_size: params.map(size), ..CreateParams::default() });
        NESTED
            .iter()
            .map(|&(what, text)| {
                let v = js.eval(&Source { text: &format!("{{ {text} }}"), file: "nested.js" }, ScriptKind::Classic).expect("the script runs");
                (what, js.enter(|a| a.local(&v).as_number().expect("a number")))
            })
            .collect()
    };
    match stack {
        Some(n) => EventLoopSet::scope_with_stack(&platform, one, size(n), run),
        None => EventLoopSet::scope(&platform, one, run),
    }
}

#[test]
fn callbacks_nest_a_thousand_deep_when_the_host_gives_them_the_stack() {
    for (what, depth) in depths(Some(16 << 20), None) {
        assert!(depth >= 1000.0, "{what}: {depth}");
    }
}

/// Without a size from the host the default holds, and it ends the recursion where it can be caught.
#[test]
fn callbacks_nest_less_deep_on_the_default_stack() {
    let (default, large) = (depths(None, None), depths(Some(16 << 20), None));
    for ((what, small), (_, large)) in default.into_iter().zip(large) {
        assert!(small >= 80.0 && small < large, "{what}: {small} and {large}");
    }
}

#[test]
fn a_loop_cannot_ask_for_more_stack_than_its_threads_have() {
    let (asked, given) = (depths(Some(2 << 20), Some(1 << 30)), depths(Some(2 << 20), None));
    assert_eq!(asked, given);
}
