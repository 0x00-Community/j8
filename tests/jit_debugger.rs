//! A debugger in front of code that runs often enough to be compiled: what it waits for stops the code wherever it runs, and the frames it sees are those of
//! the interpreter.

use std::num::NonZeroUsize;
use std::time::Duration;

use j8::frame::{CreateParams, Isolate, ScriptKind, Source, Value};
use j8builtins::Builtins;
use j8executor::{Action, Debugger, EventLoopSet, Executor, PauseOnExceptions, Paused, Reason, ScopeKind};
use j8jit::Jit;
use j8lockfree::{Chain, Fifo};
use j8platform::DefaultPlatform;

#[derive(Default)]
struct Recorder {
    actions: Fifo<Action>,
    pauses: Chain<String>,
}

impl Recorder {
    fn with(actions: &[Action]) -> Self {
        let recorder = Self::default();
        for &action in actions {
            recorder.actions.push(action);
        }
        recorder
    }

    fn pauses(&self) -> Vec<String> {
        let mut pauses: Vec<String> = self.pauses.iter().cloned().collect();
        pauses.reverse();
        pauses
    }
}

impl Debugger for Recorder {
    fn paused(&self, p: &mut Paused<'_, '_, '_, '_>) -> Action {
        let reason = match p.reason() {
            Reason::Breakpoint(_) => "breakpoint",
            Reason::Step => "step",
            Reason::Pause => "pause",
            Reason::Statement => "statement",
            Reason::Exception { .. } => "exception",
        };
        let frames: Vec<String> = p.frames().iter().map(|f| format!("{}:{}", f.function, f.line)).collect();
        let locals = p.scopes(0).into_iter().find(|s| s.kind == ScopeKind::Local).map(|s| {
            let shown = |v: Value<'_>| v.as_number().map_or_else(|| String::from("-"), |n| n.to_string());
            s.variables.into_iter().map(|(n, v)| format!("{n}={}", shown(v))).collect::<Vec<_>>().join(",")
        });
        self.pauses.push(format!("{reason} {} {}", frames.join(","), locals.unwrap_or_default()));
        self.actions.pop().unwrap_or(Action::Continue)
    }
}

const SCRIPT: &str = "function add(a, b) {
  return a + b;
}
function twice(x) {
  const y = add(x, x);
  return y;
}
function total(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    s = s + twice(i);
  }
  return s;
}
function stops(x) {
  if (x < 0) { debugger; }
  return x;
}
function around(x) {
  const r = stops(x);
  return r + 1;
}
function throws(x) {
  if (x < 0) throw x;
  return x;
}
function caught(x) {
  try { return throws(x); } catch { return 0; }
}
for (let i = 0; i < 400; i++) { total(3); around(i); caught(i); }
[3, 1, 2].sort((a, b) => a - b).join();
";

struct Session<'p> {
    isolate: Isolate<'p>,
    context: j8::frame::ScopeGlobal<'p, j8::frame::ContextBrand>,
    executor: Executor<'p>,
}

impl<'p> Session<'p> {
    /// One whose functions have all run often enough to be compiled.
    fn hot(platform: &'p DefaultPlatform, recorder: &'p Recorder, threshold: u32) -> Self {
        let mut isolate = Isolate::new(platform, CreateParams::default());
        let context = isolate.create_context(&Builtins);
        let mut session = Self { isolate, context, executor: Executor::default().with_tier(Jit::from(threshold)).with_debugger(recorder) };
        assert_eq!(session.run(SCRIPT, "main.js"), "1,2,3");
        assert_eq!(recorder.pauses(), [""; 0]);
        session
    }

    fn run(&mut self, text: &str, file: &str) -> String {
        let v = self.executor.eval(&mut self.isolate, &self.context, &Source { text, file }).expect("the script runs");
        self.isolate.enter(&self.context, &self.executor, |a| {
            let v = a.local(&v);
            String::from(&**a.to_string(v).expect("a string"))
        })
    }

    fn breakpoint(&mut self, line: u32) -> j8executor::BreakpointId {
        let executor = &self.executor;
        let breakpoint = self.isolate.enter(&self.context, executor, |a| executor.set_breakpoint(a, "main.js", line, 0)).expect("a debugger is there");
        assert_eq!(breakpoint.location.expect("the script is loaded").line, line);
        breakpoint.id
    }
}

const THRESHOLDS: [u32; 3] = [0, 1, 50];

#[test]
fn a_breakpoint_stops_in_functions_that_were_compiled() {
    let platform = DefaultPlatform::default();
    for threshold in THRESHOLDS {
        let recorder = Recorder::with(&[Action::Continue, Action::StepOut, Action::StepOver]);
        let mut session = Session::hot(&platform, &recorder, threshold);
        let breakpoint = session.breakpoint(2);
        assert_eq!(session.run("total(3)", "call.js"), "6");
        let pauses = [
            "breakpoint add:2,twice:5,total:11,:1 a=0,b=0",
            "breakpoint add:2,twice:5,total:11,:1 a=1,b=1",
            "step twice:6,total:11,:1 x=1,y=2",
            "step total:10,:1 n=3,s=2,i=1",
            "breakpoint add:2,twice:5,total:11,:1 a=2,b=2",
        ];
        assert_eq!(recorder.pauses(), pauses, "{threshold}");
        session.executor.clear_breakpoint(breakpoint);
        assert_eq!(session.run("total(300)", "call.js"), "89700");
        assert_eq!(recorder.pauses().len(), pauses.len(), "{threshold}: nothing is waited for any more");
    }
}

#[test]
fn a_breakpoint_stops_in_what_a_native_calls() {
    let platform = DefaultPlatform::default();
    for threshold in THRESHOLDS {
        let recorder = Recorder::default();
        let mut session = Session::hot(&platform, &recorder, threshold);
        session.run("const list = Array.from({ length: 300 }, (_, i) => i); list.sort((a, b) => b - a).sort((a, b) => a - b).map(twice);", "warm.js");
        assert_eq!(recorder.pauses(), [""; 0]);
        session.breakpoint(5);
        assert_eq!(session.run("list.slice(0, 2).map(twice).join()", "call.js"), "0,2");
        assert_eq!(recorder.pauses(), ["breakpoint twice:5,:1 x=0,y=-", "breakpoint twice:5,:1 x=1,y=-"], "{threshold}");
    }
}

/// The function that called is machine code when the debugger begins to wait for the end of the step, and leaves then. It has not kept `x`, which nothing reads
/// any more.
#[test]
fn a_step_goes_on_in_the_function_that_called() {
    let platform = DefaultPlatform::default();
    for threshold in THRESHOLDS {
        let recorder = Recorder::with(&[Action::StepOut]);
        let mut session = Session::hot(&platform, &recorder, threshold);
        session.run("for (let i = 0; i < 400; i++) around(i);", "warm.js");
        assert_eq!(session.run("around(-1)", "call.js"), "0");
        assert_eq!(recorder.pauses(), ["statement stops:16,around:20,:1 x=-1", "step around:21,:1 x=-,r=-1"], "{threshold}");
    }
}

#[test]
fn exceptions_stop_compiled_functions() {
    let platform = DefaultPlatform::default();
    for threshold in THRESHOLDS {
        let recorder = Recorder::default();
        let mut session = Session::hot(&platform, &recorder, threshold);
        session.executor.pause_on_exceptions(PauseOnExceptions::All);
        assert_eq!(session.run("caught(-1)", "call.js"), "0");
        assert_eq!(recorder.pauses(), ["exception throws:24,caught:28,:1 x=-1"], "{threshold}");
        session.executor.pause_on_exceptions(PauseOnExceptions::None);
        assert_eq!(session.run("caught(-1)", "call.js"), "0");
        assert_eq!(recorder.pauses().len(), 1);
    }
}

#[test]
fn a_loop_of_machine_code_is_paused() {
    let platform = DefaultPlatform::default();
    for threshold in THRESHOLDS {
        let recorder = Recorder::default();
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let js = set.spawn(Executor::default().with_tier(Jit::from(threshold)).with_debugger(&recorder), &Builtins);
            let text = "var spin = true, turns = 0;\nfunction one(x) {\n  return x + 1;\n}\nfunction loops() {\n  while (spin) {\n    turns = one(turns);\n  }\n}\nloops();";
            let ticket = js.submit(&Source { text, file: "spin.js" }, ScriptKind::Classic);
            let turns = |pauses: bool| {
                let (tx, rx) = std::sync::mpsc::channel();
                js.interrupter().interrupt(move |exe, a| {
                    if pauses {
                        exe.pause();
                    }
                    _ = tx.send(a.get_named(Value::Object(a.context.global), "turns").ok().and_then(Value::as_number));
                });
                rx.recv_timeout(Duration::from_secs(10)).ok().flatten().unwrap_or_default()
            };
            let until = |done: &dyn Fn() -> bool| {
                (0..20_000).any(|_| {
                    done() || {
                        std::thread::sleep(Duration::from_millis(1));
                        false
                    }
                })
            };
            let ran = until(&|| turns(false) >= 1e5);
            turns(true);
            let paused = until(&|| !recorder.pauses().is_empty());
            js.interrupter().interrupt(|_, a| a.set_named(Value::Object(a.context.global), "spin", Value::Bool(false)).expect("set"));
            js.wait(ticket).expect("the loop ends");
            assert!(ran && paused, "{threshold}: {ran} {paused}");
        });
        let pauses = recorder.pauses();
        assert_eq!(pauses.len(), 1, "{pauses:?}");
        assert!(pauses[0].contains("loops:"), "{pauses:?}");
    }
}
