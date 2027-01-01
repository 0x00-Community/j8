//! WebAssembly stops for a termination and an interrupt from another thread, interpreted and in machine code.

use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{CreateParams, Error, ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const SPIN: Duration = Duration::from_millis(100);

/// (func (export "f") (loop (br 0)))
const LOOP: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,9,1,7,0, 3,64,12,0,11,11]";
/// (func (export "f") (param i32) (if (local.get 0) (then (call 0 (n - 1)) (call 0 (n - 1)))))
const CALLS: &str = "[0,97,115,109,1,0,0,0, 1,5,1,96,1,127,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,23,1,21,0, 32,0,4,64, 32,0,65,1,107,16,0, 32,0,65,1,107,16,0, 11,11]";
/// (func (export "f") (block (try_table (catch_all 0) (loop (br 0)))))
const CATCHES: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,18,1,16,0, 2,64,31,64,1,2,0, 3,64,12,0,11,11,11,11]";
/// (memory (export "m") 1) (func (export "f") (result i32) (loop (br_if 0 (i32.eqz (i32.load (i32.const 0))))) (i32.load (i32.const 0)))
const WAITS: &str = "[0,97,115,109,1,0,0,0, 1,5,1,96,0,1,127, 3,2,1,0, 5,3,1,0,1, 7,9,2,1,102,0,0,1,109,2,0, 10,20,1,18,0, 3,64, 65,0,40,2,0, 69,13,0, 11, 65,0,40,2,0, 11]";

/// (memory (export "m") 4096) (func (export "f") (loop (memory.fill (i32.const 0) (i32.const 1) (i32.const 0x0fff0000)) (br 0)))
const FILLS: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 5,4,1,0,128,32, 7,9,2,1,102,0,0,1,109,2,0, 10,22,1,20,0, 3,64, 65,0, 65,1, 65,128,128,252,255,0, 252,11,0, 12,0, 11,11]";

/// (func (export "f") (loop (br_if 0 (i32.const 1))))
const LOOPS_IF: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,11,1,9,0, 3,64,65,1,13,0,11,11]";
/// (func (export "f") (loop (br_table 0 0 (i32.const 0))))
const LOOPS_BY_TABLE: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,13,1,11,0, 3,64,65,0,14,1,0,0,11,11]";
/// (func (export "f") (return_call 0))
const TAIL_CALLS: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 7,5,1,1,102,0,0, 10,6,1,4,0, 18,0,11]";

/// (memory 1 1 shared) (func (export "f") (drop (memory.atomic.wait32 (i32.const 0) (i32.const 0) (i64.const -1))))
const SLEEPS: &str = "[0,97,115,109,1,0,0,0, 1,4,1,96,0,0, 3,2,1,0, 5,4,1,3,1,1, 7,5,1,1,102,0,0, 10,15,1,13,0, 65,0,65,0,66,127,254,1,2,0,26,11]";

fn exports(module: &str) -> String {
    format!("const {{ f, m }} = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({module}))).exports;")
}

fn executors<'e>() -> [(&'static str, Executor<'e>); 3] {
    [("interpreted", Executor::default()), ("compiled", Executor::default().with_tier(Jit::from(0))), ("in the background", Executor::default().with_tier(Jit::from(0).in_background()))]
}

#[test]
fn a_termination_ends_webassembly() {
    let platform = DefaultPlatform::default();
    for (what, module, call) in [
        ("a loop", LOOP, "f()"),
        ("a loop with a condition", LOOPS_IF, "f()"),
        ("a loop that goes back by a table", LOOPS_BY_TABLE, "f()"),
        ("tail calls to itself", TAIL_CALLS, "f()"),
        ("calls without a loop", CALLS, "f(60)"),
        ("a loop in a handler for everything", CATCHES, "f()"),
        ("a loop of long instructions", FILLS, "f()"),
        ("a wait nobody ends", SLEEPS, "f()"),
        ("a loop called by JavaScript that WebAssembly's caller catches", LOOP, "[1].forEach(() => f())"),
    ] {
        for (how, executor) in executors() {
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let js = set.spawn_with_params(executor, &WebAssembly::from(Builtins), CreateParams { allow_atomics_wait: true, ..CreateParams::default() });
                let handle = js.handle();
                js.eval(&Source { text: &exports(module), file: "setup.js" }, ScriptKind::Classic).expect("the module");
                let text = format!("globalThis.after = ''; try {{ {call}; after += 'returned'; }} catch (e) {{ after += 'caught'; }} finally {{ after += 'finally'; }}");
                let start = Instant::now();
                let r = std::thread::scope(|s| {
                    s.spawn(|| {
                        std::thread::sleep(SPIN);
                        handle.terminate();
                    });
                    js.eval(&Source { text: &text, file: "stop.js" }, ScriptKind::Classic)
                });
                assert!(matches!(r, Err(Error::Terminated)), "{what}, {how}: {:?}", r.err());
                assert!(start.elapsed() < SPIN * 50, "{what}, {how}: {:?}", start.elapsed());
                js.enter(|a| {
                    let after = a.get_named(Value::Object(a.context.global), "after").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**after, "", "{what}, {how}: no handler ran");
                });
            });
        }
    }
}

/// The interrupt moves the memory and writes what the loop waits for.
#[test]
fn an_interrupt_runs_while_webassembly_loops_which_then_goes_on() {
    let platform = DefaultPlatform::default();
    for (how, executor) in executors() {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let js = set.spawn(executor, &WebAssembly::from(Builtins));
            let interrupter = js.interrupter();
            let text = format!("{} globalThis.hit = () => {{ m.grow(100); new Uint32Array(m.buffer)[0] = 7; }}; globalThis.got = f() + ',' + m.buffer.byteLength / 65536;", exports(WAITS));
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(SPIN);
                    interrupter.interrupt(|_, a| {
                        let hit = a.get_named(Value::Object(a.context.global), "hit").expect("defined");
                        a.call(hit, Value::Undefined, &[]).expect("runs");
                    });
                });
                js.eval(&Source { text: &text, file: "stop.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{how}: {e:?}"));
            });
            js.enter(|a| {
                let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                assert_eq!(&**got, "7,101", "{how}");
            });
        });
    }
}

/// Nothing asks: nothing stops.
#[test]
fn webassembly_that_nobody_stops_runs_to_its_end() {
    let platform = DefaultPlatform::default();
    for (how, executor) in executors() {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let js = set.spawn(executor, &WebAssembly::from(Builtins));
            let text = format!("{} f(18); globalThis.got = 'done'", exports(CALLS));
            js.eval(&Source { text: &text, file: "stop.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{how}: {e:?}"));
        });
    }
}
