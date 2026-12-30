use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{Error, IsolateHandle, Scope, ScopeGlobal, ScriptKind, Source, Value, ValueBrand};
use j8platform::DefaultPlatform;

const LONG: u32 = 1_000_000;

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl, reason = "an async binding that is ready at once is part of what is tested")]
    async fn double(x: f64) -> f64 {
        x * 2.0
    }

    fn wait<'scope>(a: &mut Scope<'scope, '_>, ms: f64) -> Result<Value<'scope>, Error> {
        a.after(Duration::from_secs_f64(ms / 1000.0), true).map(|(promise, _)| promise.into())
    }

    fn work(ms: f64) {
        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
    }
}

static RELEASED: AtomicBool = AtomicBool::new(false);
static HELD: std::sync::Mutex<Vec<std::task::Waker>> = std::sync::Mutex::new(Vec::new());
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn release_held() {
    RELEASED.store(true, Ordering::Release);
    for waker in HELD.lock().expect("held wakers").drain(..) {
        waker.wake();
    }
}

struct Held;

impl Future for Held {
    type Output = f64;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<f64> {
        HELD.lock().expect("held wakers").push(cx.waker().clone());
        if RELEASED.load(Ordering::Acquire) { Poll::Ready(1.0) } else { Poll::Pending }
    }
}

struct Leaving;

#[j8::object("leaving")]
impl Leaving {
    async fn held() -> f64 {
        Held.await
    }

    fn exit(a: &mut j8framework::Scope<'_, '_>) -> Result<(), j8framework::Error> {
        a.stop.exit();
        Err(j8framework::Error::Terminated)
    }
}

j8::runtime! {
    Host {
        globals: [Later, Leaving],
    }
}

fn long(seed: u32) -> String {
    format!("let n = {seed}; for (let i = 0; i < {LONG}; i++) n += i % 7; n")
}

fn long_value(seed: u32) -> String {
    (u64::from(seed) + (0..u64::from(LONG)).map(|i| i % 7).sum::<u64>()).to_string()
}

fn text(l: &EventLoop<'_>, g: &ScopeGlobal<'_, ValueBrand>) -> String {
    l.enter(|a| {
        let v = a.local(g);
        String::from(&**a.to_string(v).expect("ToString"))
    })
}

fn until(mut ok: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    ok()
}

fn settled(set: &EventLoopSet<'_, '_>) -> bool {
    let (mut last, mut since) = (set.loads(), Instant::now());
    until(|| {
        let now = set.loads();
        if now != last {
            (last, since) = (now, Instant::now());
        }
        since.elapsed() >= Duration::from_millis(200)
    })
}

#[test]
fn eight_threads_a_thousand_runtimes() {
    const THREADS: usize = 8;
    const RUNTIMES: usize = 1000;
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::new(THREADS).expect("threads"), |set| {
        let mut runtimes: Vec<j8::Runtime<'_>> = (0..RUNTIMES).map(|_| j8::Runtime::on::<Host>(set, Executor::default()).expect("runtime")).collect();
        assert_eq!(set.loads(), vec![RUNTIMES / THREADS; THREADS], "placed evenly");
        std::thread::scope(|s| {
            for (k, chunk) in runtimes.chunks_mut(RUNTIMES / THREADS).enumerate() {
                s.spawn(move || {
                    for (i, rt) in chunk.iter_mut().enumerate() {
                        let n = k * (RUNTIMES / THREADS) + i;
                        rt.eval(&format!("globalThis.id = {n}; later.double(id).then(v => globalThis.got = v);"), "a.js").expect("runs");
                        rt.run_until_idle().expect("settles");
                        let g = rt.eval("got + ':' + id", "check.js").expect("runs");
                        assert_eq!(rt.text(&g), format!("{}:{n}", 2 * n));
                    }
                });
            }
        });
    });
}

#[test]
fn split_moves_paused_scripts() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let mut loops: Vec<EventLoop<'_>> = (0..4).map(|_| set.spawn(Executor::default(), &Builtins)).collect();
        let tickets: Vec<_> = loops.iter_mut().zip(0..).map(|(l, seed)| l.submit(&Source { text: &long(seed), file: "long.js" }, ScriptKind::Classic)).collect();
        assert!(until(|| loops.iter().all(|l| l.spent() > 0)));
        let new = set.split(0);
        for ((l, t), seed) in loops.iter_mut().zip(tickets).zip(0..) {
            let g = l.wait(t).expect("runs");
            assert_eq!(text(l, &g), long_value(seed));
        }
        assert!(loops.iter().filter(|l| l.thread() == new).count() >= 2, "at least half moved to the new thread");
    });
}

#[test]
fn idle_threads_pull_and_rebalance_evens_out() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::new(2).expect("threads"), |set| {
        let mut loops: Vec<EventLoop<'_>> = (0..20).map(|_| set.spawn(Executor::default(), &Builtins)).collect();
        assert_eq!(set.loads(), vec![10, 10]);
        set.split(0);
        assert!(until(|| set.loads()[1] < 10), "an idle thread pulled: {:?}", set.loads());
        assert!(settled(set), "the idle threads stop pulling: {:?}", set.loads());
        set.rebalance();
        assert!(
            until(|| {
                let l = set.loads();
                l.iter().max().unwrap_or(&0) - l.iter().min().unwrap_or(&0) <= 1 && l.iter().sum::<usize>() == 20
            }),
            "evened out: {:?}",
            set.loads()
        );
        for (i, l) in loops.iter_mut().enumerate() {
            let g = l.eval(&Source { text: &format!("{i} * 3"), file: "x.js" }, ScriptKind::Classic).expect("runs");
            assert_eq!(text(l, &g), (i * 3).to_string());
        }
    });
}

#[test]
fn one_quota_by_weight() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let (heavy, light) = (set.spawn(Executor::default(), &Builtins), set.spawn(Executor::default(), &Builtins));
        heavy.set_weight(NonZeroUsize::new(4).expect("weight"));
        let th = heavy.submit(&Source { text: &long(0), file: "heavy.js" }, ScriptKind::Classic);
        let mut tl = light.submit(&Source { text: &long(0), file: "light.js" }, ScriptKind::Classic);
        heavy.wait(th).expect("runs");
        assert!(tl.try_take().is_none(), "the lighter event loop finished first");
        light.wait(tl).expect("runs");
        assert_eq!(set.spent().iter().sum::<u64>(), heavy.spent() + light.spent(), "steps add up");
    });
}

struct Delayed {
    after: Duration,
    started: Option<Arc<AtomicBool>>,
    ready_at: Arc<OnceLock<Instant>>,
}

impl Future for Delayed {
    type Output = j8framework::Settle;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &self.started {
            Some(done) if done.load(Ordering::Acquire) => {
                let _ = self.ready_at.set(Instant::now());
                Poll::Ready(Box::new(|_| Ok(j8framework::Value::from(7.0))))
            }
            Some(_) => Poll::Pending,
            None => {
                let (done, waker, after) = (Arc::new(AtomicBool::new(false)), cx.waker().clone(), self.after);
                let flag = Arc::clone(&done);
                std::thread::spawn(move || {
                    std::thread::sleep(after);
                    flag.store(true, Ordering::Release);
                    waker.wake();
                });
                self.started = Some(done);
                Poll::Pending
            }
        }
    }
}

#[test]
fn the_queue_is_checked_between_slices_of_a_script() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        // The future's delay follows the script's own speed, so the script still has most of its run left when the
        // future is ready, on a fast release build as on a slow debug one
        let measured = Instant::now();
        lp.eval(&Source { text: &format!("{{ {} }}", long(0)), file: "measure.js" }, ScriptKind::Classic).expect("runs");
        let after = measured.elapsed() / 5;
        let ready_at = Arc::new(OnceLock::new());
        let delayed = Delayed { after, started: None, ready_at: Arc::clone(&ready_at) };
        lp.enter(move |a| {
            let promise = a.new_promise();
            let (resolve, reject) = a.promise_resolvers(promise);
            let job = j8framework::AsyncJob::new(a.global(resolve.into()), a.global(reject.into()), Box::pin(delayed));
            assert!(a.spawn(job).is_ok(), "the event loop takes host work");
            let p = a.global(promise.into());
            let v = a.local(&p);
            a.context.global.borrow_mut(a.mc).define("p", j8framework::Property::data(v));
        });
        lp.eval(&Source { text: "globalThis.log = []; p.then(v => log.push('settled ' + v + ' after ' + log.join()));", file: "a.js" }, ScriptKind::Classic).expect("runs");
        let started = Instant::now();
        let t = lp.submit(&Source { text: &format!("{}; log.push('long done'); n", long(0)), file: "long.js" }, ScriptKind::Classic);
        let g = lp.wait(t).expect("runs");
        let finished = Instant::now();
        assert_eq!(text(&lp, &g), long_value(0));
        let ready = *ready_at.get().expect("the future was polled ready");
        assert!(ready < finished && finished - ready > (finished - started) / 4, "polled at {:?} of a {:?} script", ready - started, finished - started);
        lp.run().expect("settles");
        let log = lp.eval(&Source { text: "log.join(' | ')", file: "b.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "long done | settled 7 after long done");
    });
}

#[test]
fn a_timer_fires_between_tasks_that_never_let_the_loop_rest() {
    let platform = Host::platform(DefaultPlatform::default());
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Host::runtime(set, Executor::default()).expect("runtime");
        let script = "
            globalThis.log = [];
            let tasks = 0;
            for (const ms of [20, 10]) later.wait(ms).then(() => log.push(ms));
            (async () => {
                while (log.length < 2 && tasks < 400) {
                    tasks = await later.double(++tasks) / 2;
                    later.work(2);
                }
                log.push(tasks < 100);
            })();";
        rt.eval(script, "t.js").expect("runs");
        rt.run_until_idle().expect("settles");
        let log = rt.eval("log.join()", "check.js").expect("runs");
        assert_eq!(rt.text(&log), "10,20,true");
    });
}

#[test]
fn thenable_assimilation_orders_jobs_and_settles_once() {
    let platform = Host::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Host::runtime(set, Executor::default()).expect("runtime");
        let script = r"
            const log = [];
            const lateError = {};
            const thenable = {
                get then() {
                    log.push('get');
                    return function (resolve, reject) {
                        log.push('call');
                        resolve(7);
                        reject(lateError);
                        throw lateError;
                    };
                },
            };
            Promise.resolve(thenable)
                .then(value => {
                    log.push('value ' + value);
                    throw lateError;
                })
                .catch(reason => log.push('caught ' + (reason === lateError)));
            Promise.resolve().then(() => log.push('peer'));
            log.push('sync');
        ";
        rt.eval(script, "microtasks.js").expect("script runs");
        rt.run_until_idle().expect("loop settles");
        let result = rt.eval("log.join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&result), "get|sync|call|peer|value 7|caught true");
    });
}

#[test]
fn wasm_jsapi_harness_reports_falsy_failures() {
    let platform = Host::platform(DefaultPlatform::default());
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Host::runtime(set, Executor::default()).expect("runtime");
        rt.eval(include_str!("wasmjsapi.harness.js"), "wpt-harness.js").expect("harness runs");
        rt.eval(
            r"
            const log = [];
            console.log = line => log.push(line);
            test(() => { throw undefined; }, 'sync');
            promise_test(() => Promise.reject(undefined), 'promise');
            test(() => {}, 'control');
            test(t => {
                t.add_cleanup(() => { throw null; });
                t.add_cleanup(() => console.log('second cleanup'));
            }, 'cleanup');
            __run();
            ",
            "wpt-cases.js",
        )
        .expect("cases run");
        rt.run_until_idle().expect("promise tests settle");
        let got = rt.eval("setup(() => { throw null; }); test(() => {}, 'setup'); log.join('|')", "wpt-check.js").expect("check runs");
        assert_eq!(rt.text(&got), "FAIL\tsync\tundefined|PASS\tcontrol|second cleanup|FAIL\tcleanup\tnull|FAIL\tpromise\tundefined|DONE|FAIL\tsetup\tnull",);
    });
}

#[test]
fn atomics_wait_async_resolves_in_fifo_order_across_agents() {
    let platform = DefaultPlatform::default();
    let shared = j8::Shared(j8::SharedMemory::new(16, None).unwrap());
    EventLoopSet::scope(&platform, NonZeroUsize::new(2).unwrap(), |set| {
        let waiter = j8::Runtime::on::<Host>(set, Executor::default()).unwrap();
        let notifier = j8::Runtime::on::<Host>(set, Executor::default()).unwrap();
        waiter.set("shared", shared.clone()).unwrap();
        notifier.set("shared", shared).unwrap();
        let result = waiter
            .eval(
                r"
            const values = new Int32Array(shared, 8);
            const first = Atomics.waitAsync(values, 0, 0, 60_000);
            const second = Atomics.waitAsync(values, 0, 0);
            globalThis.outcomes = [];
            first.value.then(x => outcomes.push('first:' + x));
            second.value.then(x => outcomes.push('second:' + x));
            [Object.keys(first).join(','), first.async, first.value instanceof Promise].join('|')
        ",
                "wait.js",
            )
            .unwrap();
        assert_eq!(waiter.text(&result), "async,value|true|true");

        let notify = |source| notifier.text(&notifier.eval(source, "notify.js").unwrap());
        assert_eq!(notify("Atomics.notify(new BigInt64Array(shared), 0)"), "0");
        assert_eq!(notify("Atomics.notify(new BigInt64Array(shared), 1, 1)"), "1");
        let outcomes = || waiter.text(&waiter.eval("outcomes.join(',')", "check.js").unwrap());
        assert!(until(|| outcomes() == "first:ok"));
        assert_eq!(notify("Atomics.notify(new BigInt64Array(shared), 1)"), "1");
        assert!(until(|| outcomes() == "first:ok,second:ok"));
        assert_eq!(notify("Atomics.notify(new BigInt64Array(shared), 1)"), "0");
    });
}

#[test]
fn atomics_wait_async_honors_immediate_results_and_real_timeouts() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let runtime = j8::Runtime::on::<Host>(set, Executor::default()).unwrap();
        let eval = |source| runtime.text(&runtime.eval(source, "wait.js").unwrap());
        let start = Instant::now();
        assert_eq!(
            eval(
                r"
            const words = new BigInt64Array(new SharedArrayBuffer(16));
            const miss = Atomics.waitAsync(words, 0, 1n, 0);
            const zero = Atomics.waitAsync(words, 0, 0n, 0);
            globalThis.outcomes = [];
            Atomics.waitAsync(words, 0, 0n, 25).value.then(x => outcomes.push(x));
            Atomics.waitAsync(words, 1, 0n).value.then(x => outcomes.push(x));
            Atomics.notify(words, 1);
            Promise.resolve().then(() => outcomes.push('microtask'));
            const tiny = Atomics.waitAsync(words, 0, 0n, Number.MIN_VALUE);
                [miss.async, miss.value, zero.async, zero.value, tiny.async].join(',')
        "
            ),
            "false,not-equal,false,timed-out,true"
        );
        assert!(until(|| eval("outcomes.join(',')") == "ok,microtask,timed-out"));
        assert!(start.elapsed() >= Duration::from_millis(25));
        assert_eq!(eval("Atomics.notify(words, 0)"), "0");
    });
}

#[test]
fn atomics_wait_async_drops_waiters_with_their_agent() {
    let platform = DefaultPlatform::default();
    let memory = j8::SharedMemory::new(16, None).unwrap();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let waiter = j8::Runtime::on::<Host>(set, Executor::default()).unwrap();
        waiter.set("shared", j8::Shared(memory.clone())).unwrap();
        let result = waiter.eval("Atomics.waitAsync(new Int32Array(shared), 0, 0).async", "wait.js").unwrap();
        assert_eq!(waiter.text(&result), "true");
    });
    assert_eq!(memory.notify(0, usize::MAX), 0);
}

fn even(set: &EventLoopSet<'_, '_>, total: usize) -> bool {
    let l = set.loads();
    l.iter().max().unwrap_or(&0) - l.iter().min().unwrap_or(&0) <= 1 && l.iter().sum::<usize>() == total
}

#[test]
fn rebalances_racing_with_pulls_still_even_out() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::new(2).expect("threads"), |set| {
        let loops: Vec<EventLoop<'_>> = (0..60).map(|_| set.spawn(Executor::default(), &Builtins)).collect();
        for round in 0..6 {
            let busiest = set.loads().iter().enumerate().max_by_key(|&(_, l)| *l).map_or(0, |(i, _)| i);
            set.split(busiest);
            std::thread::scope(|s| {
                s.spawn(|| set.rebalance());
                s.spawn(|| set.rebalance());
            });
            assert!(until(|| even(set, loops.len())), "round {round}: evened out: {:?}", set.loads());
        }
    });
}

const EXIT_BOUND: Duration = Duration::from_secs(5);

fn ended_while_host_work_was_out(script: &str, exit: impl FnOnce(IsolateHandle) + Send) -> (Duration, Result<(), j8framework::Error>, String) {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.store(false, Ordering::Release);
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        lp.enter(<Host as j8::Host>::install);
        lp.eval(&Source { text: "globalThis.log = []; leaving.held().then(() => log.push('held settled'));", file: "held.js" }, ScriptKind::Classic).expect("runs");
        let evaluated = lp.eval(&Source { text: script, file: "exit.js" }, ScriptKind::Classic).map(drop);
        let (handle, ended) = (lp.handle(), AtomicBool::new(false));
        let (took, ran) = std::thread::scope(|s| {
            s.spawn(|| {
                exit(handle);
                let deadline = Instant::now() + EXIT_BOUND;
                while !ended.load(Ordering::Acquire) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                release_held();
            });
            let started = Instant::now();
            let ran = lp.run();
            ended.store(true, Ordering::Release);
            (started.elapsed(), ran)
        });
        let log = lp.enter(|a| {
            let log = a.get_named(a.context.global.into(), "log").expect("the log");
            let joined = a.get_named(log, "length").expect("its length");
            String::from(&**a.to_string(joined).expect("ToString"))
        });
        (took, evaluated.and(ran), log)
    })
}

#[test]
fn exit_from_a_native_ends_the_loop_while_host_work_is_still_out() {
    let (took, outcome, logged) = ended_while_host_work_was_out("log.push('before'); leaving.exit(); log.push('after exit')", |_| {});
    assert!(took < EXIT_BOUND, "run waited {took:?} for the host job after exit");
    assert!(matches!(outcome, Err(j8framework::Error::Terminated)), "{outcome:?}");
    assert_eq!(logged, "1", "only what ran before exit is logged");
}

#[test]
fn exit_from_another_thread_ends_the_loop_while_host_work_is_still_out() {
    let (took, outcome, logged) = ended_while_host_work_was_out("log.push('before')", |handle| {
        std::thread::sleep(Duration::from_millis(50));
        handle.exit();
    });
    assert!(took < EXIT_BOUND, "run waited {took:?} for the host job after exit");
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(logged, "1", "the held job never settled into JS after exit");
}
