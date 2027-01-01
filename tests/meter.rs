//! Compute units: the host is asked when they run low and when they run out, and decides what becomes of the code.

use std::num::NonZeroUsize;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use j8::{EventLoop, EventLoopSet, Meter, Usage, Verdict};
use j8executor::{Executor, WebAssembly};
use j8framework::{Error, ScriptKind, Source};
use j8lockfree::Chain;
use j8platform::DefaultPlatform;

type Asked = Arc<Chain<Usage>>;

struct Host<F> {
    asked: Asked,
    say: F,
}

impl<F: FnMut(&Usage) -> Verdict> Meter for Host<F> {
    fn reached(&mut self, usage: &Usage) -> Verdict {
        self.asked.push(*usage);
        (self.say)(usage)
    }
}

/// How a script runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Way {
    #[default]
    Interpreted,
    /// Everything is compiled before it first runs.
    Compiled,
    /// As shipped: interpreted while the types it sees are recorded, and compiled in the background once it is hot.
    Shipped,
}

impl Way {
    const ALL: [Self; 3] = [Self::Interpreted, Self::Compiled, Self::Shipped];

    fn executor<'p>(self) -> Executor<'p> {
        match self {
            Self::Interpreted => Executor::default(),
            Self::Compiled => Executor::default().with_tier(j8jit::Jit::from(0)),
            Self::Shipped => Executor::default().with_tier(j8jit::Jit::default()),
        }
    }
}

/// How long a test waits for what is to come at once.
const PATIENCE: Duration = Duration::from_secs(30);

fn with_loop<R>(way: Way, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let engine = way.executor();
        f(&set.spawn(engine, &WebAssembly::from(j8builtins::Builtins)))
    })
}

fn metered(cu: u32, say: impl FnMut(&Usage) -> Verdict + Send + 'static, f: impl FnOnce(&EventLoop<'_>, &Asked)) {
    metered_in(Way::Shipped, cu, say, f);
}

fn metered_in(way: Way, cu: u32, say: impl FnMut(&Usage) -> Verdict + Send + 'static, f: impl FnOnce(&EventLoop<'_>, &Asked)) {
    with_loop(way, |rt| {
        let asked = Asked::default();
        rt.set_meter(Some(Box::new(Host { asked: Arc::clone(&asked), say })));
        rt.purse().add(cu);
        f(rt, &asked);
    });
}

fn eval(rt: &EventLoop<'_>, text: &str) -> Result<f64, Error> {
    let v = rt.eval(&Source { text, file: "meter.js" }, ScriptKind::Classic)?;
    Ok(rt.enter(|a| a.local(&v).as_number().unwrap_or(f64::NAN)))
}

const LOOP: &str = "{ let n = 0; for (let i = 0; i < 1000000; i++) n += i & 1; n }";
const LONG: &str = "{ let n = 0; for (let i = 0; i < 4000000; i++) n += i & 1; n }";
const FOREVER: [(&str, &str); 4] = [
    ("a loop", "for (;;);"),
    ("a loop in a callback of a builtin", "[1].forEach(() => { for (;;); })"),
    ("a loop of builtins", "for (;;) 'x'.repeat(100000).toUpperCase();"),
    ("a loop in WebAssembly", "new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0,1,4,1,96,0,0,3,2,1,0,7,5,1,1,102,0,0,10,9,1,7,0,3,64,12,0,11,11]))).exports.f()"),
];

#[test]
fn enough_units_ask_nobody() {
    metered(
        1000,
        |_| Verdict::Terminate,
        |rt, asked| {
            assert_eq!(eval(rt, LOOP).unwrap(), 500_000.0);
            assert!(asked.is_empty());
            let left = rt.purse().left();
            assert!((900..999).contains(&left), "{left} left");
        },
    );
}

#[test]
fn without_a_meter_nothing_is_counted() {
    with_loop(Way::Shipped, |rt| {
        assert_eq!(eval(rt, LOOP).unwrap(), 500_000.0);
        assert_eq!(rt.purse().left(), 0);
    });
}

#[test]
fn whatever_runs_on_is_terminated_when_the_host_says_so() {
    for ((what, text), way) in FOREVER.iter().flat_map(|c| Way::ALL.map(|way| (c, way))) {
        metered_in(
            way,
            5,
            |_| Verdict::Terminate,
            |rt, asked| {
                let began = Instant::now();
                assert!(matches!(eval(rt, text), Err(Error::Terminated)), "{what}");
                assert!(began.elapsed() < Duration::from_secs(5), "{what}: {:?}", began.elapsed());
                let first = *asked.iter().last().expect("the host was asked");
                assert!((-1..=0).contains(&first.cu), "{what}: {first:?}");
                assert!(first.su.total > 0, "{what}: {first:?}");
                rt.purse().add(1000);
                assert_eq!(eval(rt, "1 + 1").unwrap(), 2.0, "{what}: the isolate goes on");
            },
        );
    }
}

#[test]
fn code_waits_for_units_and_goes_on_where_it_was() {
    let (pause, pauses) = mpsc::channel();
    let end = pause.clone();
    metered(
        1,
        move |_| {
            pause.send(true).expect("the test listens");
            Verdict::Pause
        },
        |rt, asked| {
            let purse = rt.purse();
            std::thread::scope(|s| {
                let done = s.spawn(move || {
                    let r = eval(rt, LONG);
                    end.send(false).expect("the test listens");
                    r
                });
                let (mut waits, mut asleep) = (0, 0);
                while pauses.recv_timeout(PATIENCE).expect("it pauses or ends") {
                    let left = purse.left();
                    std::thread::sleep(Duration::from_millis(5));
                    assert_eq!(purse.left(), left, "nothing runs while it waits");
                    asleep += usize::from(purse.is_paused());
                    waits += 1;
                    assert!(waits < 1000);
                    purse.add(1);
                }
                assert!(asleep > 0, "the purse tells that code waits");
                assert_eq!(done.join().unwrap().unwrap(), 2_000_000.0);
                assert!(waits >= 3, "waited {waits} times");
            });
            assert!(asked.iter().all(|u| u.pausable));
        },
    );
}

#[test]
fn waiting_code_can_be_terminated() {
    // The loop goes to sleep while the termination is asked for: each round meets it at another point
    for _ in 0..50 {
        let (pause, pauses) = mpsc::channel();
        metered(
            1,
            move |_| {
                pause.send(()).expect("the test listens");
                Verdict::Pause
            },
            |rt, _| {
                std::thread::scope(|s| {
                    let done = s.spawn(|| eval(rt, "for (;;);"));
                    pauses.recv_timeout(PATIENCE).expect("it pauses");
                    assert!(!done.is_finished());
                    rt.handle().terminate();
                    assert!(matches!(done.join().unwrap(), Err(Error::Terminated)));
                });
            },
        );
    }
}

#[test]
fn a_call_from_native_code_cannot_pause_and_says_so() {
    metered(
        1,
        |u| if u.pausable || u.cu > -4 { Verdict::Continue } else { Verdict::Terminate },
        |rt, asked| {
            assert!(matches!(eval(rt, "[1].forEach(() => { for (;;); })"), Err(Error::Terminated)));
            assert!(asked.iter().all(|u| !u.pausable), "{asked:?}");
            let cu: Vec<i64> = asked.iter().map(|u| u.cu).collect();
            assert_eq!(cu, [-4, -3, -2, -1], "the last first: asked again after every further unit");
        },
    );
}

#[test]
fn the_host_hears_of_a_low_account_once_and_can_add_units_when_asked() {
    let (give, given) = mpsc::channel::<j8::Purse>();
    let (pause, pauses) = mpsc::channel();
    let mut purse = None;
    metered(
        6,
        move |u| {
            if u.cu <= 0 {
                purse.get_or_insert_with(|| given.try_recv().expect("the purse was handed over")).add(50);
            }
            pause.send(()).expect("the test listens");
            Verdict::Pause
        },
        |rt, asked| {
            rt.purse().set_low(3);
            give.send(rt.purse()).expect("the host is there");
            std::thread::scope(|s| {
                let done = s.spawn(|| eval(rt, LONG));
                pauses.recv_timeout(PATIENCE).expect("it pauses");
                assert_eq!(asked.iter().map(|u| u.cu).collect::<Vec<_>>(), [2], "low, not out");
                rt.purse().add(0);
                assert_eq!(done.join().unwrap().unwrap(), 2_000_000.0);
            });
        },
    );
}

#[test]
fn every_way_to_run_uses_the_same_units_and_a_callback_is_paid_for_once() {
    let used = |way: Way, calls: usize| {
        with_loop(way, |rt| {
            rt.set_meter(Some(Box::new(Host { asked: Asked::default(), say: |_: &Usage| Verdict::Terminate })));
            rt.purse().add(1000);
            eval(rt, &format!("for (let k = 0; k < {calls}; k++) [1].forEach(() => {LOOP});")).unwrap();
            1000 - rt.purse().left()
        })
    };
    let [one, three] = [1, 3].map(|calls| used(Way::Interpreted, calls));
    assert!((3 * one - three).abs() <= 3, "{one} and {three}");
    for way in Way::ALL {
        let other = used(way, 3);
        assert!((three - other).abs() <= 1, "{way:?}: {three} and {other}");
    }
}

/// The message of an error quotes the expression that failed, for which the code of the function is read again.
#[test]
fn reading_code_again_for_a_message_is_paid_for() {
    let used = |comment: usize| {
        with_loop(Way::Interpreted, |rt| {
            rt.set_meter(Some(Box::new(Host { asked: Asked::default(), say: |_: &Usage| Verdict::Terminate })));
            rt.purse().add(1000);
            let calls = "try { x(); } catch { n++; }".repeat(100);
            let n = eval(rt, &format!("(() => {{ /*{}*/ let n = 0, x; for (let k = 0; k < 10; k++) {{ {calls} }} return n; }})()", "-".repeat(comment)));
            assert_eq!(n.expect("enough units"), 1000.0);
            1000 - rt.purse().left()
        })
    };
    let (short, long) = (used(0), used(50_000));
    assert!(long > short + 10, "{short} and {long}");
}

/// Machine code that goes from one function straight into another charges for both, and the callee's own loop too.
#[test]
fn functions_called_in_turn_use_the_same_units_however_they_run() {
    let text = "{ const h = [(x) => { for (let k = 0; k < 3; k++) x++; return x; }, (x) => x + 2]; let s = 0; for (let i = 0; i < 400000; i++) s = h[i & 1](s) & 1023; }";
    let used = Way::ALL.map(|way| {
        with_loop(way, |rt| {
            rt.set_meter(Some(Box::new(Host { asked: Asked::default(), say: |_: &Usage| Verdict::Terminate })));
            rt.purse().add(1000);
            rt.eval(&Source { text, file: "meter.js" }, ScriptKind::Classic).expect("enough units");
            1000 - rt.purse().left()
        })
    });
    assert!(used[0] > 5, "{used:?}");
    assert!(used.iter().all(|u| (u - used[0]).abs() <= 1), "{used:?}");
}
