use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use std::num::NonZeroUsize;

use j8executor::EventLoopSet;
use j8framework::{CreateParams, Error, Isolate, ScriptKind, Source};
use j8platform::DefaultPlatform;

const SPIN: Duration = Duration::from_millis(50);
/// How soon a termination is to be seen; a debug build runs many times slower
const SEEN: Duration = Duration::from_millis(if cfg!(debug_assertions) { 2000 } else { 500 });

#[test]
fn terminate_from_another_thread() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default().with_tier(j8jit::Jit::from(0));
    let cx = isolate.create_context(&Builtins);
    let handle = isolate.handle();
    let text = "function spin() { let n = 0; for (;;) n++; } try { spin(); } catch (e) { globalThis.caught = 1; } finally { globalThis.fin = 1; }";
    let r = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(SPIN);
            handle.terminate();
        });
        executor.eval(&mut isolate, &cx, &Source { text, file: "spin.js" })
    });
    assert!(matches!(r, Err(Error::Terminated)), "{:?}", r.as_ref().err());
    assert!(!handle.is_terminating(), "reset when leaving the outermost entry");
    let after = executor.eval(&mut isolate, &cx, &Source { text: "`${typeof caught} ${typeof fin} ${1 + 1}`", file: "after.js" }).expect("the isolate stays usable");
    let text = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&after);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    assert_eq!(text, "undefined undefined 2");
}

const SPINS: [(&str, &str); 5] = [
    ("top level", "for (;;) {}"),
    ("in a function", "function spin() { for (;;) {} } spin()"),
    ("after an await", "async function spin() { await null; for (;;) {} } spin()"),
    ("in two functions that call each other in turn", "const h = [(n) => n < 2 ? n : h[n & 1](n - 1) + h[n & 1](n - 2), (n) => n < 2 ? n : h[n & 1](n - 2) + h[n & 1](n - 1)]; h[0](90)"),
    ("in a promise callback", "Promise.resolve().then(() => { for (;;) {} })"),
];

fn terminate_on_an_event_loop(jit: bool) {
    let platform = DefaultPlatform::default();
    for (what, text) in SPINS {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
            let js = set.spawn(executor, &Builtins);
            let handle = js.handle();
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(SPIN);
                    handle.terminate();
                });
                js.eval(&Source { text, file: "spin.js" }, ScriptKind::Module).and_then(|_| js.run())
            });
            assert!(matches!(r, Err(Error::Terminated)), "{what}: {:?}", r.as_ref().err());
            assert!(!handle.is_terminating(), "{what}: reset when the loop gives up the turn");
            let after = js.eval(&Source { text: "1 + 1", file: "after.js" }, ScriptKind::Classic);
            assert!(after.is_ok(), "{what}: the loop stays usable");
        });
    }
}

#[test]
fn terminate_on_an_event_loop_interpreted() {
    terminate_on_an_event_loop(false);
}

#[test]
fn terminate_on_an_event_loop_compiled() {
    terminate_on_an_event_loop(true);
}

const BACKTRACKS: usize = 29;

const NATIVE_LOOPS: [(&str, &str); 5] = [
    ("includes on an array-like", "Array.prototype.includes.call({ length: 2 ** 53 - 1 }, 1)"),
    ("indexOf on a sparse array", "const a = []; a.length = 2 ** 32 - 1; a.indexOf(1)"),
    ("lastIndexOf on an array-like", "Array.prototype.lastIndexOf.call({ length: 2 ** 53 - 1 }, 1)"),
    ("join on a sparse array", "const a = []; a.length = 2 ** 32 - 1; a[4e9] = 1; a.join('')"),
    ("reverse on an array-like", "Array.prototype.reverse.call({ length: 2 ** 53 - 1 })"),
];

/// A native loop over an array-like runs no script, but may walk up to 2^53 − 1 indices: it stops too.
fn terminate_a_native_loop(jit: bool) {
    stops_when_terminated(&NATIVE_LOOPS, jit);
}

fn stops_when_terminated(cases: &[(&'static str, &'static str)], jit: bool) {
    let patience = Duration::from_secs(5);
    let mut failed = Vec::new();
    for &(what, body) in cases {
        let text = wrapped(body);
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
            let cx = isolate.create_context(&Builtins);
            let handle = isolate.handle();
            let (r, asked) = std::thread::scope(|s| {
                let stop = s.spawn(|| {
                    std::thread::sleep(SPIN);
                    let asked = std::time::Instant::now();
                    handle.terminate();
                    asked
                });
                let r = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "regexp.js" });
                (r, stop.join().expect("termination was asked"))
            });
            let late = asked.elapsed();
            let after = executor.eval(&mut isolate, &cx, &Source { text: "`${typeof caught} ${1 + 1}`", file: "after.js" }).map(|v| {
                isolate.enter(&cx, &executor, |a| {
                    let v = a.local(&v);
                    String::from(&**a.to_string(v).expect("ToString"))
                })
            });
            _ = send.send((format!("{:?}", r.err()), late, format!("{after:?}")));
        });
        let Ok((error, late, after)) = recv.recv_timeout(patience) else {
            failed.push(format!("{what}: still running {patience:?} after it started"));
            continue;
        };
        eprintln!("{} {what}: stopped {late:?} after termination was asked", if jit { "compiled" } else { "interpreted" });
        if error != "Some(Terminated)" || late >= SEEN || after != "Ok(\"undefined 2\")" {
            failed.push(format!("{what}: {error}, stopped {late:?} after termination was asked, then {after}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

fn wrapped(body: &str) -> String {
    let text = format!("'{}!'", "a".repeat(BACKTRACKS));
    format!("try {{ {} }} catch (e) {{ globalThis.caught = 1 }}", body.replace("TEXT", &text))
}

#[test]
fn terminate_a_native_loop_interpreted() {
    terminate_a_native_loop(false);
}

#[test]
fn terminate_a_native_loop_compiled() {
    terminate_a_native_loop(true);
}

const STORE_LOOPS: [(&str, &str); 2] = [
    ("stores between old objects", "const o = []; for (let i = 0; i < 100000; i++) o.push({ f: null }); (function (a, b) { for (;;) { a.f = b; b.f = a; } })(o[0], o[1])"),
    ("new objects stored in an old one", "(function (h) { for (;;) h.f = { v: h.n }; })({ f: null, n: 1 })"),
];

#[test]
fn terminate_a_loop_of_stores_interpreted() {
    stops_when_terminated(&STORE_LOOPS, false);
}

#[test]
fn terminate_a_loop_of_stores_compiled() {
    stops_when_terminated(&STORE_LOOPS, true);
}
