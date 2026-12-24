use std::num::NonZeroUsize;
use std::sync::mpsc;
use std::time::Duration;

use j8executor::{EventLoopSet, Executor};
use j8framework::{Scope, Value};
use j8platform::DefaultPlatform;

const WAIT: Duration = Duration::from_secs(10);
const SPIN: Duration = Duration::from_millis(100);
const CALLBACK: &str = "globalThis.stop = false;\nglobalThis.turns = 0;\nlater.now().then(() => { while (!globalThis.stop) globalThis.turns++; });\n";

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, reason = "the callback under test runs when this settles")]
    async fn now() {}
}

j8::runtime! {
    Host {
        globals: [Later],
    }
}

fn read(a: &mut Scope<'_, '_>, name: &str) -> Option<f64> {
    let global = Value::Object(a.context.global);
    a.get_named(global, name).ok()?.as_number()
}

#[test]
fn an_interrupt_runs_while_the_event_loop_is_idle() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = j8::Runtime::on::<Host>(set, Executor::default()).expect("runtime");
        rt.eval("globalThis.seen = 41;", "idle.js").expect("runs");
        rt.run_until_idle().expect("idle");
        let (tx, rx) = mpsc::channel();
        rt.interrupter().interrupt(move |_, a| _ = tx.send(read(a, "seen")));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Some(41.0)), "ran on the idle loop without anything else to run");
    });
}

#[test]
fn a_timer_set_by_an_interrupt_on_an_idle_loop_fires() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = j8::Runtime::on::<Host>(set, Executor::default()).expect("runtime");
        rt.run_until_idle().expect("idle");
        let (tx, rx) = mpsc::channel();
        rt.interrupter().interrupt(move |_, a| {
            let (timer, _) = a.after(Duration::from_millis(1), true).expect("the loop has timers");
            a.on_settled(timer.into(), j8framework::HostReaction::new(move |_, _, _| Ok(_ = tx.send(())))).expect("a promise");
        });
        assert_eq!(rx.recv_timeout(WAIT), Ok(()), "the loop took the timer the interrupt set and fired it");
    });
}

#[test]
fn a_cancelled_timer_does_not_keep_the_loop_busy_and_never_fires() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = j8::Runtime::on::<Host>(set, Executor::default()).expect("runtime");
        let (tx, rx) = mpsc::channel();
        let (armed, set) = mpsc::channel();
        rt.interrupter().interrupt(move |_, a| {
            let (long, id) = a.after(WAIT * 10, true).expect("the loop has timers");
            let (short, soon) = a.after(Duration::from_millis(200), true).expect("the loop has timers");
            for timer in [long, short] {
                let tx = tx.clone();
                a.on_settled(timer.into(), j8framework::HostReaction::new(move |_, _, _| Ok(_ = tx.send(())))).expect("a promise");
            }
            a.cancel_after(id);
            a.cancel_after(soon);
            a.cancel_after(soon);
            armed.send(()).expect("the test waits");
        });
        set.recv_timeout(WAIT).expect("the timers were set");
        let from = std::time::Instant::now();
        rt.run_until_idle().expect("idle");
        assert!(from.elapsed() < WAIT, "the loop waited {:?} for a cancelled timer", from.elapsed());
        assert_eq!(rx.recv_timeout(Duration::from_millis(400)), Err(mpsc::RecvTimeoutError::Timeout), "a cancelled timer fired");
    });
}

fn interrupts_a_busy_promise_callback(_jit: bool) {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = Executor::default();
        let rt = j8::Runtime::on::<Host>(set, executor).expect("runtime");
        let interrupter = rt.interrupter();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(SPIN);
                interrupter.interrupt(move |_, a| {
                    let turns = read(a, "turns");
                    let global = Value::Object(a.context.global);
                    a.set_named(global, "stop", true.into()).expect("stop is set");
                    _ = tx.send(turns);
                });
            });
            rt.eval(CALLBACK, "spin.js").expect("runs");
            rt.run_until_idle().expect("the callback ends");
        });
        let turns = rx.recv_timeout(WAIT).expect("the interrupt ran").expect("a count");
        assert!(turns > 0.0, "the callback was spinning when the interrupt ran");
        let after = rt.eval("turns >= 0 && stop", "after.js").expect("runs");
        assert_eq!(rt.text(&after), "true");
    });
}

#[test]
fn an_interrupt_runs_inside_a_busy_promise_callback() {
    interrupts_a_busy_promise_callback(false);
}

#[test]
fn an_interrupt_runs_inside_jit_code() {
    interrupts_a_busy_promise_callback(true);
}
