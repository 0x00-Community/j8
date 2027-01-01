use std::num::NonZeroUsize;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use j8::frame::{CreateParams, Isolate, Quota, ScriptKind, Source, Value};
use j8builtins::Builtins;
use j8executor::{Action, Breakpoint, Debugger, EventLoop, EventLoopSet, Executor, PauseOnExceptions, Paused, Reason, ScopeKind};
use j8lockfree::{Chain, Fifo};
use j8platform::DefaultPlatform;

const SCRIPT: &str = "function add(a, b) {
  const sum = a + b;
  return sum;
}
function main() {
  let x = 1;
  let y = add(x, 2);
  y = y * 10;
  return y;
}
main();
";

#[derive(Default)]
struct Recorder {
    actions: Fifo<Action>,
    evaluate: Fifo<&'static str>,
    pauses: Chain<String>,
}

impl Recorder {
    fn with(actions: &[Action], evaluate: &[&'static str]) -> Self {
        let recorder = Self::default();
        for &action in actions {
            recorder.actions.push(action);
        }
        for expr in evaluate {
            recorder.evaluate.push(expr);
        }
        recorder
    }

    fn pauses(&self) -> Vec<String> {
        let mut pauses: Vec<String> = self.pauses.iter().cloned().collect();
        pauses.reverse();
        pauses
    }
}

fn text<'s>(p: &mut Paused<'_, 's, '_, '_>, v: Value<'s>) -> String {
    p.scope.to_string(v).map_or_else(|_| String::from("?"), |s| String::from(&**s))
}

impl Debugger for Recorder {
    fn paused(&self, p: &mut Paused<'_, '_, '_, '_>) -> Action {
        let (action, expr) = (self.actions.pop().unwrap_or(Action::Continue), self.evaluate.pop());
        let reason = match p.reason().clone() {
            Reason::Breakpoint(ids) => format!("breakpoint {}", ids.len()),
            Reason::Step => String::from("step"),
            Reason::Pause => String::from("pause"),
            Reason::Statement => String::from("debugger"),
            Reason::Exception { value, uncaught } => format!("exception {} uncaught={uncaught}", text(p, value)),
        };
        let frames = p.frames();
        let top = &frames[0];
        let locals = p.scopes(0).into_iter().find(|s| s.kind == ScopeKind::Local).map(|s| {
            let vars: Vec<String> = s.variables.into_iter().map(|(n, v)| format!("{n}={}", text(p, v))).collect();
            vars.join(",")
        });
        let evaluated = expr.map(|e| match p.evaluate(0, e) {
            Ok(v) => text(p, v),
            Err(_) => String::from("threw"),
        });
        let line = format!("{reason} | {}:{} | {} | {} | {}", top.function, top.line, frames.len(), locals.unwrap_or_default(), evaluated.unwrap_or_default());
        self.pauses.push(line);
        action
    }
}

struct Session<'p> {
    isolate: Isolate<'p>,
    cx: j8::frame::ScopeGlobal<'p, j8::frame::ContextBrand>,
}

impl<'p> Session<'p> {
    fn new(platform: &'p DefaultPlatform) -> Self {
        let mut isolate = Isolate::new(platform, CreateParams::default());
        let cx = isolate.create_context(&Builtins);
        Self { isolate, cx }
    }

    fn breakpoint(&mut self, executor: &Executor<'p>, script: &str, line: u32, column: u32) -> Option<Breakpoint> {
        self.isolate.enter(&self.cx, executor, |a| executor.set_breakpoint(a, script, line, column))
    }

    fn run(&mut self, executor: &Executor<'p>, script: &str, file: &str) -> Result<String, String> {
        let g = executor.eval(&mut self.isolate, &self.cx, &Source { text: script, file }).map_err(|e| e.to_string())?;
        Ok(self.isolate.enter(&self.cx, executor, |a| {
            let v = a.local(&g);
            a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s))
        }))
    }
}

#[test]
fn breakpoint_steps_scopes_and_evaluation() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[Action::StepInto, Action::StepOver, Action::StepOut, Action::Continue], &["x + 41", "a * b", "sum", "y"]);
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    let bp = session.breakpoint(&executor, "main.js", 7, 0).expect("a debugger is attached");
    assert_eq!(bp.location, None, "the script is not loaded yet");
    assert_eq!(session.run(&executor, SCRIPT, "main.js"), Ok(String::from("30")));
    assert_eq!(
        recorder.pauses(),
        ["breakpoint 1 | main:7 | 2 | x=1,y=undefined | 42", "step | add:2 | 3 | a=1,b=2,sum=undefined | 2", "step | add:3 | 3 | a=1,b=2,sum=3 | 3", "step | main:8 | 2 | x=1,y=3 | 3",]
    );
}

#[test]
fn cleared_breakpoints_and_debugger_statements() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::default();
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    let bp = session.breakpoint(&executor, "cleared.js", 2, 0).expect("a debugger is attached");
    executor.clear_breakpoint(bp.id);
    assert_eq!(session.run(&executor, "let n = 1;\nn += 1;\ndebugger;\nn;\n", "cleared.js"), Ok(String::from("2")));
    assert_eq!(recorder.pauses(), ["debugger | :3 | 1 |  | "]);
}

/// The common cases run by a short way that looks at no breakpoint while the debugger waits for nothing. Wherever it begins to wait, in the code that runs or
/// in what a native called, the code around goes on by the other way.
#[test]
fn stepping_begins_in_code_that_ran_without_a_debugger_waiting() {
    const SCRIPT: &str = "function inner(v) {
  let w = v + 1;
  if (w === 2) debugger;
  w = w * 2;
  return w;
}
function outer(n) {
  let sum = 0;
  for (let i = 0; i < n; i++) {
    sum = sum + i;
  }
  const all = [0, 1, 2].map(inner);
  sum = sum + all[1];
  const direct = inner(1);
  sum = sum + direct;
  return sum;
}
outer(40);
outer(3);
";
    let platform = DefaultPlatform::default();
    let pauses = |actions: &[Action], waiting: bool| {
        let recorder = Recorder::with(actions, &[]);
        let mut session = Session::new(&platform);
        let executor = Executor::default().with_debugger(&recorder);
        if waiting {
            executor.pause_on_exceptions(PauseOnExceptions::All);
        }
        assert_eq!(session.run(&executor, SCRIPT, "main.js"), Ok(String::from("11")));
        recorder.pauses()
    };
    for actions in [[Action::StepOver; 12], [Action::StepInto; 12], [Action::StepOut; 12]] {
        assert_eq!(pauses(&actions, false), pauses(&actions, true));
    }
    let stepped = pauses(&[Action::StepOver; 9], false);
    let places: Vec<&str> = stepped.iter().map(|p| p.split(" | ").nth(1).expect("a place")).collect();
    assert_eq!(places, ["inner:3", "inner:4", "inner:5", "inner:2", "inner:3", "inner:4", "inner:5", "outer:13", "outer:14", "inner:3", "inner:3", "inner:3"]);
}

#[test]
fn breakpoints_resolve_in_loaded_scripts() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[], &["a + b"]);
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    assert_eq!(session.run(&executor, "function f(a, b) {\n  return a + b;\n}\n", "lib.js"), Ok(String::from("undefined")));
    let bp = session.breakpoint(&executor, "lib.js", 2, 0).expect("a debugger is attached");
    assert_eq!(bp.location.map(|l| (l.line, l.column)), Some((2, 3)));
    assert_eq!(session.run(&executor, "f(20, 22);\n", "call.js"), Ok(String::from("42")));
    assert_eq!(recorder.pauses(), ["breakpoint 1 | f:2 | 2 | a=20,b=22 | 42"]);
}

#[test]
fn captured_variables_read_from_contexts() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[], &["count + step"]);
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    let script = "function counter(step) {\n  let count = 10;\n  return () => {\n    count += step;\n    return count;\n  };\n}\ncounter(5)();\n";
    session.breakpoint(&executor, "closure.js", 4, 0);
    assert_eq!(session.run(&executor, script, "closure.js"), Ok(String::from("15")));
    assert_eq!(recorder.pauses(), ["breakpoint 1 | :4 | 2 |  | 15"]);
}

#[test]
fn exceptions_pause_by_mode() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::default();
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    let script = "function boom(m) { throw new Error(m); }\ntry { boom('caught'); } catch (e) {}\ntry { boom('finally'); } finally {}\n";
    executor.pause_on_exceptions(PauseOnExceptions::Uncaught);
    assert!(session.run(&executor, script, "uncaught.js").is_err());
    executor.pause_on_exceptions(PauseOnExceptions::All);
    assert!(session.run(&executor, script, "all.js").is_err());
    assert_eq!(
        recorder.pauses(),
        [
            "exception Error: finally uncaught=true | boom:1 | 2 | m=finally | ",
            "exception Error: caught uncaught=false | boom:1 | 2 | m=caught | ",
            "exception Error: finally uncaught=true | boom:1 | 2 | m=finally | ",
        ]
    );
}

#[test]
fn an_exception_through_a_native_pauses_once() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::default();
    let mut session = Session::new(&platform);
    let executor = Executor::default().with_debugger(&recorder);
    executor.pause_on_exceptions(PauseOnExceptions::All);
    let script = "try { [1].forEach(() => { throw new Error('inner'); }); } catch (e) {}\n[2].forEach(() => { throw new Error('outer'); });\n";
    assert!(session.run(&executor, script, "native.js").is_err());
    assert_eq!(recorder.pauses(), ["exception Error: inner uncaught=false | :1 | 2 |  | ", "exception Error: outer uncaught=true | :2 | 2 |  | ",]);
}

#[test]
fn rejections_of_async_functions_are_predicted() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default().with_debugger(&recorder), &Builtins);
        js.interrupter().interrupt(|exe, _| exe.pause_on_exceptions(PauseOnExceptions::Uncaught));
        let script = "async function late(m) { await null; throw new Error(m); }\n(async () => { try { await late('awaited'); } catch (e) {} })();\nlate('lost');\n";
        js.eval(&Source { text: script, file: "async.js" }, ScriptKind::Classic).expect("runs");
        js.run().expect("idle");
    });
    assert_eq!(recorder.pauses(), ["exception Error: lost uncaught=true | late:1 | 1 | m=lost | "]);
}

fn answer(js: &EventLoop<'_>, g: &j8::frame::ScopeGlobal<'_, j8::frame::ValueBrand>) -> String {
    js.enter(|a| {
        let v = a.local(g);
        a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s))
    })
}

#[test]
fn an_interrupt_pauses_a_busy_loop() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[], &["spin = false"]);
    let (result, armed, tries, state) = EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default().with_debugger(&recorder), &Builtins);
        let script = "var spin = true, end = Date.now() + 20000;\nvar turns = 0;\nwhile (spin && Date.now() < end) {\n  turns++;\n}\nturns > 0;\n";
        let ticket = js.submit(&Source { text: script, file: "spin.js" }, ScriptKind::Classic);
        let handle = js.handle();
        let (finished, watch) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|threads| {
            let watched = handle.clone();
            // the test fails instead of hanging: the JS thread is stopped 30 s in, whatever state it is in
            let watchdog = threads.spawn(move || {
                let late = watch.recv_timeout(Duration::from_secs(30)) == Err(RecvTimeoutError::Timeout);
                if late {
                    watched.terminate();
                }
                late
            });
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut armed = None;
            let mut tries = Vec::new();
            while armed.is_none() && Instant::now() < deadline {
                let (tx, rx) = std::sync::mpsc::channel();
                js.interrupter().interrupt(move |exe, a| {
                    let turns = a.get_named(Value::Object(a.context.global), "turns").ok().and_then(Value::as_number);
                    if turns.is_some_and(|t| t > 0.0) {
                        exe.pause();
                    }
                    _ = tx.send(turns);
                });
                match rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(Some(t)) if t > 0.0 => armed = Some(t),
                    Ok(t) => tries.push(format!("{t:?}")),
                    Err(_) => tries.push("lost".to_owned()),
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if armed.is_none() {
                // never paused: stop the loop now, so the failure comes with its diagnostics instead of a wait
                handle.terminate();
            }
            let result = js.wait(ticket).map_or_else(|e| format!("not finished: {e:?}"), |g| answer(&js, &g));
            drop(finished);
            if watchdog.join().unwrap_or(false) {
                tries.push("stopped by the 30 s watchdog".to_owned());
            }
            let state = js.eval(&Source { text: "`spin=${spin} turns=${turns}`", file: "state.js" }, ScriptKind::Classic).map_or_else(|e| format!("state unreadable: {e:?}"), |g| answer(&js, &g));
            (result, armed, tries, state)
        })
    });
    let why = format!("armed at turns={armed:?}, earlier tries={tries:?}, after: {state}, pauses={:?}", recorder.pauses());
    assert!(armed.is_some(), "never paused the loop: {why}");
    assert_eq!(result, "true", "{why}");
    assert_eq!(recorder.pauses(), ["pause | :3 | 1 |  | false"], "{why}");
}

#[test]
fn a_pause_asked_for_between_two_slices_stops_the_script_that_goes_on() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[], &["spin = false"]);
    let executor = Executor::default().with_debugger(&recorder);
    let mut session = Session::new(&platform);
    let script = "var spin = true;\nvar turns = 0;\nwhile (spin && turns < 1e5) {\n  turns++;\n}\nturns < 1e5;\n";
    let mut job = executor.start(&Source { text: script, file: "spin.js" }, ScriptKind::Classic).expect("compiles");
    let mut go_on = || executor.resume(&mut session.isolate, &session.cx, &mut job, &mut Quota::from(1000)).expect("runs");
    assert!(go_on().is_none(), "the loop is not over in one slice");
    executor.pause();
    let v = (0..1000).find_map(|_| go_on()).expect("the loop ends");
    let result = session.isolate.enter(&session.cx, &executor, |a| {
        let v = a.local(&v);
        a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s))
    });
    let pauses = recorder.pauses();
    assert_eq!(pauses.len(), 1, "{pauses:?}");
    assert!(pauses[0].starts_with("pause | :3 |") || pauses[0].starts_with("pause | :4 |"), "{pauses:?}");
    assert_eq!(result, "true", "it stopped before the loop was over by itself");
}

#[test]
fn an_interrupt_sets_a_breakpoint_while_the_loop_is_idle() {
    let platform = DefaultPlatform::default();
    let recorder = Recorder::with(&[], &["a + b"]);
    let result = EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default().with_debugger(&recorder), &Builtins);
        js.eval(&Source { text: "function f(a, b) {\n  return a + b;\n}\n", file: "lib.js" }, ScriptKind::Classic).expect("runs");
        let (tx, rx) = std::sync::mpsc::channel();
        js.interrupter().interrupt(move |exe, a| _ = tx.send(exe.set_breakpoint(a, "lib.js", 2, 0).and_then(|bp| bp.location).map(|l| (l.line, l.column))));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(Some((2, 3))), "placed while nothing ran");
        let g = js.eval(&Source { text: "f(20, 22);\n", file: "call.js" }, ScriptKind::Classic).expect("runs");
        answer(&js, &g)
    });
    assert_eq!(result, "42");
    assert_eq!(recorder.pauses(), ["breakpoint 1 | f:2 | 2 | a=20,b=22 | 42"]);
}

#[test]
fn evaluation_has_the_receiver_of_the_frame() {
    let platform = DefaultPlatform::default();
    let script = |function: &str, call: &str| format!("globalThis.o = {{ n: 7 }}; {function}\n{call}");
    for (function, call, want) in [
        ("function f() { 'use strict'; debugger; }", "f()", "undefined undefined"),
        ("function f() { debugger; }", "f()", "object global"),
        ("function f() { 'use strict'; debugger; }", "f.call(5)", "number 5"),
        ("function f() { debugger; }", "f.call(5)", "object 5"),
        ("function f() { 'use strict'; debugger; }", "f.call(null)", "object null"),
        ("function f() { debugger; }", "f.call(o)", "object o"),
        ("class A { static f() { debugger; } }", "(0, A.f)()", "undefined undefined"),
        ("function f() { 'use strict'; (() => { debugger; })(); }", "f()", "undefined undefined"),
        ("function f() { 'use strict'; (() => { debugger; return this; })(); }", "f.call(5)", "number 5"),
        ("function f() { (() => { debugger; })(); }", "f.call(o)", "object o"),
        ("", "debugger", "object global"),
        ("", "'use strict'; debugger", "object global"),
        ("", "(() => { debugger })()", "object global"),
        ("class B { constructor() { this.b = 1; } toString() { return 'B' + this.b; } } class A extends B { constructor() { super(); debugger; } }", "new A()", "object B1"),
        ("class B {} class A extends B { constructor() { debugger; super(); } }", "new A()", "threw"),
        ("class A { x = (() => { debugger; })(); toString() { return 'A'; } }", "new A()", "object A"),
        ("class A { toString() { return 'A'; } *g() { yield 1; debugger; } }", "[...new A().g()]", "object A"),
        ("function f() { 'use strict'; eval('debugger'); }", "f.call(5)", "number 5"),
    ] {
        let recorder = Recorder::with(&[Action::Continue], &["typeof this + ' ' + (this === globalThis ? 'global' : this === o ? 'o' : this)"]);
        let mut session = Session::new(&platform);
        let executor = Executor::default().with_debugger(&recorder);
        session.run(&executor, &script(function, call), "this.js").expect("the script runs");
        let pauses = recorder.pauses();
        assert_eq!(pauses.iter().filter_map(|l| l.rsplit(" | ").next()).collect::<Vec<_>>(), [want], "{function} {call}");
    }
}
