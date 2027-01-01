use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use std::num::NonZeroUsize;

use j8executor::EventLoopSet;
use j8framework::{CreateParams, Error, Isolate, ScriptKind, Source};
use j8platform::DefaultPlatform;

const SPIN: Duration = Duration::from_millis(50);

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

const SPINS: [(&str, &str); 4] = [
    ("top level", "for (;;) {}"),
    ("in a function", "function spin() { for (;;) {} } spin()"),
    ("after an await", "async function spin() { await null; for (;;) {} } spin()"),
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

fn wasm(wat: &str) -> String {
    let buf = wast::parser::ParseBuffer::new(wat).expect("lexes");
    let mut module = wast::parser::parse::<wast::Wat>(&buf).expect("parses");
    let bytes = module.encode().expect("encodes");
    format!("new Uint8Array([{}])", bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(","))
}

const WASM_SPINS: [(&str, &str); 6] = [
    ("a loop", r#"(module (func (export "spin") (loop br 0)))"#),
    ("a loop with br_if", r#"(module (func (export "spin") (loop (br_if 0 (i32.const 1)))))"#),
    ("a loop with br_table", r#"(module (func (export "spin") (loop (br_table 0 0 (i32.const 0)))))"#),
    ("a loop of calls", r#"(module (func $f) (func (export "spin") (loop (call $f) (br 0))))"#),
    ("a tail call to itself", r#"(module (func $spin (export "spin") (return_call $spin)))"#),
    ("a wait nobody ends", r#"(module (memory 1 1 shared) (func (export "spin") (drop (memory.atomic.wait32 (i32.const 0) (i32.const 0) (i64.const -1)))))"#),
];

fn terminate_wasm(jit: bool) {
    const DEADLINE: Duration = Duration::from_secs(10);
    for (what, wat) in WASM_SPINS {
        let text = format!("const {{ spin }} = new WebAssembly.Instance(new WebAssembly.Module({})).exports; try {{ spin() }} catch (e) {{ globalThis.caught = String(e) }}", wasm(wat));
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let platform = DefaultPlatform::default();
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
                let wasm = j8executor::WebAssembly::from(Builtins);
                let wasm = match executor.wasm_tier() {
                    Some(t) => wasm.with_tier(t),
                    None => wasm,
                };
                let js = set.spawn_with_params(executor, &wasm, j8framework::CreateParams { allow_atomics_wait: true, ..j8framework::CreateParams::default() });
                let handle = js.handle();
                let started = std::time::Instant::now();
                let r = std::thread::scope(|s| {
                    s.spawn(|| {
                        std::thread::sleep(SPIN);
                        handle.terminate();
                    });
                    js.eval(&Source { text: &text, file: "spin.js" }, ScriptKind::Classic).and_then(|_| js.run())
                });
                let took = started.elapsed();
                let terminated = matches!(r, Err(Error::Terminated));
                let reset = !handle.is_terminating();
                let caught = js.eval(&Source { text: "typeof caught", file: "after.js" }, ScriptKind::Classic).map(|v| js.enter(|a| a.local(&v).as_string().map(|s| String::from(&**s))));
                let _ = done.send((terminated, format!("{r:?}"), took, reset, caught.ok().flatten()));
            });
        });
        let (terminated, r, took, reset, caught) = wait.recv_timeout(DEADLINE).unwrap_or_else(|_| panic!("jit {jit}, {what}: still running {DEADLINE:?} after terminate()"));
        assert!(terminated, "jit {jit}, {what}: {r}");
        assert!(took < Duration::from_secs(2), "jit {jit}, {what}: stopped after {took:?}");
        assert!(reset, "jit {jit}, {what}: reset when the loop gives up the turn");
        assert_eq!(caught.as_deref(), Some("undefined"), "jit {jit}, {what}: termination is not a catchable trap");
    }
}

#[test]
fn terminate_wasm_interpreted() {
    terminate_wasm(false);
}

#[test]
fn terminate_wasm_compiled() {
    terminate_wasm(true);
}
