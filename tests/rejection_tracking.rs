use std::sync::Mutex;
use std::time::Duration;

use j8::frame::{JsObject, Platform, Pool, Scope, Settled, Task, Value};
use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    Tracking {}
}

#[derive(Default)]
struct Tracker {
    inner: DefaultPlatform,
    events: Mutex<Vec<String>>,
}

impl Pool for Tracker {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, jobs: Vec<Task<'_>>) {
        self.inner.run(jobs);
    }
}

impl Platform for Tracker {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn unhandled_rejection<'scope>(&self, scope: &mut Scope<'scope, '_>, _: JsObject<'scope>, reason: Value<'scope>) {
        let reason = text(scope, reason);
        self.events.lock().unwrap().push(format!("unhandled {reason}"));
    }

    fn rejection_handled<'scope>(&self, scope: &mut Scope<'scope, '_>, promise: JsObject<'scope>) {
        let reason = match Scope::promise_state(promise.into()) {
            Some(Settled::Rejected(reason)) => text(scope, reason),
            _ => String::from("<not rejected>"),
        };
        self.events.lock().unwrap().push(format!("handled {reason}"));
    }
}

fn text<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) -> String {
    a.to_string(v).map_or_else(|_| String::from("<ToString threw>"), |s| String::from(&**s))
}

fn events(steps: &[&str]) -> Vec<String> {
    let platform = Tracking::platform(Tracker::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Tracking::runtime(set, Executor::default()).expect("runtime");
        for step in steps {
            rt.eval(step, "tracking.js").expect("the step runs");
            rt.run_until_idle().expect("the loop settles");
        }
    });
    platform.inner().events.lock().unwrap().clone()
}

#[test]
fn a_handler_added_after_the_report_is_tracked_once() {
    let got = events(&["globalThis.p = Promise.reject('late');", "p.catch(() => {});", "p.then(null, () => {}); p.catch(() => {});"]);
    assert_eq!(got, ["unhandled late", "handled late"]);
}

#[test]
fn a_handler_added_before_the_report_is_tracked_without_a_report() {
    let got = events(&["const p = Promise.reject('early'); p.catch(() => {}); p.catch(() => {});"]);
    assert_eq!(got, ["handled early"]);
}

#[test]
fn pending_and_fulfilled_promises_are_not_tracked() {
    let got = events(&["globalThis.resolve = null; globalThis.p = new Promise((r) => { resolve = r; }); p.then(() => {});", "Promise.resolve(1).then(() => {}); resolve(2); p.then(() => {});"]);
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn a_promise_handled_before_it_rejects_is_not_tracked() {
    let got = events(&["globalThis.reject = null; new Promise((_, r) => { reject = r; }).catch(() => {});", "reject('had a handler');"]);
    assert!(got.is_empty(), "{got:?}");
}
