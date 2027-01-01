use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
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

    #[allow(clippy::panic, reason = "a host that panics is what is tested")]
    fn boom() {
        panic!("the host panics");
    }
}

/// Host work that is still out when the agent exits. It settles after [`HELD`] all the same, so a loop that waits for it fails the test instead of hanging.
struct Held(Instant);

impl Future for Held {
    type Output = f64;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<f64> {
        let left = self.0.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Poll::Ready(1.0);
        }
        let waker = cx.waker().clone();
        std::thread::spawn(move || {
            std::thread::sleep(left);
            waker.wake();
        });
        Poll::Pending
    }
}

struct Leaving;

#[j8::object("leaving")]
impl Leaving {
    async fn held() -> f64 {
        Held(Instant::now() + HELD).await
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
    ready_at: std::sync::mpsc::Sender<Instant>,
}

impl Future for Delayed {
    type Output = j8framework::Settle;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &self.started {
            Some(done) if done.load(Ordering::Acquire) => {
                let _ = self.ready_at.send(Instant::now());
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
        let (ready_at, ready) = std::sync::mpsc::channel();
        let delayed = Delayed { after, started: None, ready_at };
        lp.enter(move |a| {
            let promise = a.new_promise();
            let (resolve, reject) = a.promise_resolvers(promise);
            let job = j8framework::AsyncJob::new(a.global(resolve.into()), a.global(reject.into()), Box::pin(delayed));
            assert!(a.spawn(job).is_ok(), "the event loop takes host work");
            let p = a.global(promise.into());
            let v = a.local(&p);
            a.context.global.define(a.mc, "p", j8framework::Property::data(v));
        });
        lp.eval(&Source { text: "globalThis.log = []; p.then(v => log.push('settled ' + v + ' after ' + log.join()));", file: "a.js" }, ScriptKind::Classic).expect("runs");
        let started = Instant::now();
        let t = lp.submit(&Source { text: &format!("{}; log.push('long done'); n", long(0)), file: "long.js" }, ScriptKind::Classic);
        let g = lp.wait(t).expect("runs");
        let finished = Instant::now();
        assert_eq!(text(&lp, &g), long_value(0));
        let ready = ready.try_recv().expect("the future was polled ready");
        assert!(ready < finished && finished - ready > (finished - started) / 4, "polled at {:?} of a {:?} script", ready - started, finished - started);
        lp.run().expect("settles");
        let log = lp.eval(&Source { text: "log.join(' | ')", file: "b.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "long done | settled 7 after long done");
    });
}

/// Whether a gate is open, and the waker of the job waiting on it.
type GateSide = (Arc<AtomicBool>, Arc<Mutex<Option<Waker>>>);

/// Host work that is ready once its gate opens, settling with its number.
struct Gate {
    open: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
    number: f64,
}

impl Future for Gate {
    type Output = j8framework::Settle;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.open.load(Ordering::Acquire) {
            let number = self.number;
            return Poll::Ready(Box::new(move |_| Ok(j8framework::Value::from(number))));
        }
        *self.waker.lock().expect("not poisoned") = Some(cx.waker().clone());
        Poll::Pending
    }
}

#[test]
fn jobs_woken_together_settle_in_wake_order() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        let gates: Vec<GateSide> = (0..2).map(|_| (Arc::default(), Arc::default())).collect();
        let spawned = gates.clone();
        lp.enter(move |a| {
            for ((open, waker), (name, number)) in spawned.into_iter().zip([("p0", 0.0), ("p1", 1.0)]) {
                let promise = a.new_promise();
                let (resolve, reject) = a.promise_resolvers(promise);
                let gate = Gate { open, waker, number };
                let job = j8framework::AsyncJob::new(a.global(resolve.into()), a.global(reject.into()), Box::pin(gate));
                assert!(a.spawn(job).is_ok(), "the event loop takes host work");
                let p = a.global(promise.into());
                let v = a.local(&p);
                a.context.global.define(a.mc, name, j8framework::Property::data(v));
            }
        });
        lp.eval(&Source { text: "globalThis.log = []; p0.then(v => log.push(v)); p1.then(v => log.push(v));", file: "a.js" }, ScriptKind::Classic).expect("runs");
        assert!(until(|| gates.iter().all(|(_, waker)| waker.lock().expect("not poisoned").is_some())), "both jobs were polled");
        // Both wakes come while a script runs, so the loop takes them in one batch; the job in the later slot is woken first
        let t = lp.submit(&Source { text: &long(0), file: "long.js" }, ScriptKind::Classic);
        std::thread::sleep(Duration::from_millis(1));
        for (open, waker) in gates.iter().rev() {
            open.store(true, Ordering::Release);
            waker.lock().expect("not poisoned").take().expect("polled").wake();
        }
        lp.wait(t).expect("runs");
        lp.run().expect("settles");
        let log = lp.eval(&Source { text: "log.join()", file: "b.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "1,0");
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
fn a_checkpoint_hook_runs_before_and_after_the_jobs_of_a_checkpoint() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        let setup = "globalThis.log = []; globalThis.ticks = []; globalThis.nextTick = f => ticks.push(f); globalThis.hook = () => { while (ticks.length) ticks.shift()(); };";
        lp.eval(&Source { text: setup, file: "setup.js" }, ScriptKind::Classic).expect("runs");
        lp.enter(|a| {
            let hook = a.get_named(a.context.global.into(), "hook").expect("the hook");
            a.set_checkpoint_hook(hook);
        });
        let script = "Promise.resolve().then(() => log.push('promise'));
            nextTick(() => log.push('tick'));
            nextTick(() => Promise.resolve().then(() => { log.push('promise from a tick'); nextTick(() => log.push('tick from a promise')); }));";
        lp.eval(&Source { text: script, file: "order.js" }, ScriptKind::Classic).expect("runs");
        let log = lp.eval(&Source { text: "log.join()", file: "log.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "tick,promise,promise from a tick,tick from a promise");
        // A checkpoint that ends early (here: its first job, the hook, taken and never run) does not keep the next one from calling the hook
        lp.enter(|a| {
            let _ = a.next_job();
        });
        lp.eval(&Source { text: "log.length = 0; nextTick(() => log.push('tick only'));", file: "ticks.js" }, ScriptKind::Classic).expect("runs");
        let log = lp.eval(&Source { text: "log.join()", file: "log.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "tick only", "the next checkpoint calls the hook again");
        lp.enter(|a| a.set_checkpoint_hook(j8framework::Value::Undefined));
        lp.eval(&Source { text: "log.length = 0; Promise.resolve().then(() => log.push('promise')); nextTick(() => log.push('tick'));", file: "off.js" }, ScriptKind::Classic).expect("runs");
        let log = lp.eval(&Source { text: "log.join()", file: "log.js" }, ScriptKind::Classic).expect("runs");
        assert_eq!(text(&lp, &log), "promise", "without the hook the queued tick does not run");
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
fn runtimes_block_in_atomics_wait_only_when_their_params_allow_it() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let source = "try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10) } catch (e) { e.constructor.name }";
        let default = j8::Runtime::on::<Host>(set, Executor::default()).unwrap();
        assert_eq!(default.text(&default.eval(source, "wait.js").unwrap()), "TypeError");
        let params = j8::frame::CreateParams { allow_atomics_wait: true, ..j8::frame::CreateParams::default() };
        let allowed = j8::Runtime::on_with_params::<Host>(set, Executor::default(), params).unwrap();
        assert_eq!(allowed.text(&allowed.eval(source, "wait.js").unwrap()), "timed-out");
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

const HELD: Duration = Duration::from_secs(3);

fn ended_while_host_work_was_out(script: &str, exit: impl FnOnce(IsolateHandle) + Send) -> (Duration, Result<(), j8framework::Error>, String) {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        lp.enter(<Host as j8::Host>::install);
        lp.eval(&Source { text: "globalThis.log = []; leaving.held().then(() => log.push('held settled'));", file: "held.js" }, ScriptKind::Classic).expect("runs");
        let evaluated = lp.eval(&Source { text: script, file: "exit.js" }, ScriptKind::Classic).map(drop);
        let handle = lp.handle();
        let (took, ran) = std::thread::scope(|s| {
            s.spawn(|| exit(handle));
            let started = Instant::now();
            let ran = lp.run();
            (started.elapsed(), ran)
        });
        let logged = lp.enter(|a| {
            let log = a.get_named(a.context.global.into(), "log").expect("the log");
            let length = a.get_named(log, "length").expect("its length");
            String::from(&**a.to_string(length).expect("ToString"))
        });
        (took, evaluated.and(ran), logged)
    })
}

#[test]
fn exit_from_a_native_ends_the_loop_while_host_work_is_still_out() {
    let (took, outcome, logged) = ended_while_host_work_was_out("log.push('before'); leaving.exit(); log.push('after exit')", |_| {});
    assert!(took < HELD / 2, "run waited {took:?} for the host job after exit");
    assert!(matches!(outcome, Err(j8framework::Error::Terminated)), "{outcome:?}");
    assert_eq!(logged, "1", "only what ran before exit is logged");
}

#[test]
fn exit_from_another_thread_ends_the_loop_while_host_work_is_still_out() {
    let (took, outcome, logged) = ended_while_host_work_was_out("log.push('before')", |handle| {
        std::thread::sleep(Duration::from_millis(50));
        handle.exit();
    });
    assert!(took < HELD / 2, "run waited {took:?} for the host job after exit");
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(logged, "1", "the held job never settled into JS after exit");
}

#[test]
fn a_termination_is_not_an_exit_and_the_loop_still_waits_for_host_work() {
    let (took, outcome, _) = ended_while_host_work_was_out("log.push('before')", |handle| handle.terminate());
    assert!(took > HELD / 2, "run returned after {took:?} with the host job still out");
    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn an_exit_is_for_good_and_a_termination_can_be_cancelled() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        let handle = lp.handle();
        let runs = || lp.eval(&Source { text: "{ let n = 0; for (let i = 0; i < 100000; i++) n += i; }", file: "loop.js" }, ScriptKind::Classic);
        handle.terminate();
        handle.cancel_terminate();
        assert!(!handle.has_exited());
        let ran = runs().map(drop);
        assert!(ran.is_ok(), "a cancelled termination leaves the agent running: {ran:?}");
        handle.exit();
        handle.cancel_terminate();
        assert!(handle.has_exited());
        for _ in 0..2 {
            let ran = runs().map(drop);
            assert!(matches!(ran, Err(j8framework::Error::Terminated)), "nothing runs after an exit: {ran:?}");
        }
    });
}

/// Whoever has the answer of a script reads all that it took, the last slice included. More event loops than processors, so
/// that a loop's thread is often held up right after it answered.
#[test]
fn what_a_script_took_is_known_with_its_answer() {
    let took = |js: &EventLoop<'_>, text: &str| {
        let before = js.spent();
        js.eval(&Source { text, file: "spent.js" }, ScriptKind::Classic).expect("the script runs");
        js.spent() - before
    };
    std::thread::scope(|s| {
        for _ in 0..3 * std::thread::available_parallelism().map_or(4, NonZeroUsize::get) {
            s.spawn(|| {
                let platform = DefaultPlatform::default();
                EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                    let js = set.spawn(Executor::default(), &Builtins);
                    for i in 0..1000 {
                        let (short, long) = (took(&js, "1"), took(&js, "for (let i = 0; i < 1000; i++);"));
                        assert!(short > 0 && short < 100 && long > 1000, "round {i}: {short} and {long} steps");
                    }
                    assert_eq!(set.spent().iter().sum::<u64>(), js.spent(), "the thread's count has it too");
                });
            });
        }
    });
}

/// Threads added at once from several places all come up: each has its number, is counted, and serves.
#[test]
fn threads_added_at_the_same_time_all_serve() {
    const ADDERS: usize = 4;
    const EACH: usize = 4;
    let platform = DefaultPlatform::default();
    for _ in 0..20 {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let mut new: Vec<usize> = std::thread::scope(|s| {
                let adders: Vec<_> = (0..ADDERS).map(|_| s.spawn(|| (0..EACH).map(|_| set.split(0)).collect::<Vec<_>>())).collect();
                adders.into_iter().flat_map(|a| a.join().expect("adder")).collect()
            });
            new.sort_unstable();
            assert_eq!(new, (1..=ADDERS * EACH).collect::<Vec<_>>());
            assert_eq!(set.threads(), ADDERS * EACH + 1);
            let loops: Vec<_> = (0..set.threads()).map(|_| set.spawn(Executor::default(), &Builtins)).collect();
            let mut homes: Vec<usize> = loops.iter().map(EventLoop::thread).collect();
            homes.sort_unstable();
            homes.dedup();
            assert!(homes.len() > 1, "more than one of them serves");
            for l in &loops {
                l.eval(&Source { text: "1 + 1", file: "one.js" }, ScriptKind::Classic).expect("eval");
            }
        });
    }
}

/// When a thread of the set cannot be started, `scope` fails; it does not wait forever for the threads that were started before.
#[test]
#[cfg(target_os = "linux")]
fn a_thread_that_cannot_start_does_not_leave_the_scope_waiting() {
    let me = std::env::current_exe().expect("this test program");
    // Room for some of the threads, not for all of them.
    let mut child = std::process::Command::new("sh")
        .args(["-c", "ulimit -v 4000000 && exec \"$0\" --exact --ignored more_threads_than_fit"])
        .arg(me)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sh");
    let until = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("the child") {
            break status;
        }
        if Instant::now() > until {
            child.kill().expect("kill the child");
            child.wait().expect("the child");
            panic!("the scope waits for threads nobody told to end");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(101), "the child fails, as not all threads fit");
}

#[test]
#[ignore = "run by a_thread_that_cannot_start_does_not_leave_the_scope_waiting, with little memory"]
fn more_threads_than_fit() {
    // One thread for the platform itself, or its pool would take all the room.
    let platform = DefaultPlatform::from(NonZeroUsize::MIN);
    // Stacks this large are what does not fit: it is a stack that fails, and what is left is enough for the C library, which aborts the process when it
    // cannot note what a thread is to drop.
    let stack = NonZeroUsize::new(64 << 20).expect("not zero");
    EventLoopSet::scope_with_stack(&platform, NonZeroUsize::new(200).expect("not zero"), stack, |_| ());
}

/// What `ask` panics with, on a loop whose thread is ended by a panic: while `ask` waits when `during`, before it otherwise.
fn asked_of_a_dead_loop(during: bool, ask: fn(&EventLoopSet<'_, '_>, &EventLoop<'_>)) -> String {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let platform = DefaultPlatform::default();
        let _ = std::panic::catch_unwind(|| {
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let js = set.spawn(Executor::default(), &Builtins);
                js.enter(<Host as j8::Host>::install);
                let boom = js.submit(&Source { text: if during { "for (let i = 0; i < 1e6; i++); later.boom()" } else { "later.boom()" }, file: "boom.js" }, ScriptKind::Classic);
                if !during {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(js.wait(boom)))).expect_err("the script does not end");
                }
                let what = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(set, &js))).expect_err("nobody answers");
                tell.send(what.downcast_ref::<String>().cloned().or_else(|| what.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default()).expect("listened to");
            });
        });
    });
    told.recv_timeout(Duration::from_secs(30)).unwrap_or_else(|_| "waits for good".to_owned())
}

#[test]
fn nothing_waits_for_a_loop_whose_thread_panicked() {
    type Ask = fn(&EventLoopSet<'_, '_>, &EventLoop<'_>);
    let asks: [(&str, Ask); 10] = [
        ("eval", |_, js| drop(js.eval(&Source { text: "1", file: "after.js" }, ScriptKind::Classic))),
        ("try_take", |_, js| {
            let mut ticket = js.submit(&Source { text: "1", file: "after.js" }, ScriptKind::Classic);
            while ticket.try_take().is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }),
        ("call", |_, js| drop(js.call(|a| Ok((a.get_named(j8framework::Value::Object(a.context.global), "String")?, Vec::new()))))),
        ("run", |_, js| drop(js.run())),
        ("enter", |_, js| {
            js.enter(|_| ());
            js.run().expect("no error");
        }),
        ("heap_used", |_, js| while js.heap_used() > 0 {}),
        ("set_heap_limit", |_, js| {
            loop {
                js.set_heap_limit(None, None);
            }
        }),
        ("set_heap_room", |_, js| {
            loop {
                js.set_heap_room(None);
            }
        }),
        ("set_meter", |_, js| {
            loop {
                js.set_meter(None);
            }
        }),
        ("spawn", |set, js| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| js.run()));
            drop(set.spawn(Executor::default(), &Builtins));
        }),
    ];
    for (name, ask) in asks {
        for during in [false, true] {
            let said = asked_of_a_dead_loop(during, ask);
            assert!(said.contains("the event loop's thread has shut down"), "{name}, asked {}: {said}", if during { "before the panic" } else { "after it" });
        }
    }
}

/// Has something panic on the thread of a loop, and waits for it.
type Break = fn(&EventLoop<'_>);

/// Whether the other thread's loop and new ones answer once whoever waited knows that the first thread is gone.
fn the_rest_after(name: &str, end: Break) {
    let platform = DefaultPlatform::default();
    let (tell, told) = std::sync::mpsc::channel();
    // It has `tell`, so that nobody listens for good when it panics elsewhere
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        EventLoopSet::scope(&platform, NonZeroUsize::new(2).expect("two"), |set| {
            let loops: Vec<_> = (0..2).map(|_| set.spawn(Executor::default(), &Builtins)).collect();
            assert_ne!(loops[0].thread(), loops[1].thread());
            loops[0].enter(<Host as j8::Host>::install);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| end(&loops[0]))).expect_err("the panic is passed on");
            // At once: both threads have one loop, and it is the first one's turn
            let next = set.spawn(Executor::default(), &Builtins);
            set.rebalance();
            let more = set.spawn(Executor::default(), &Builtins);
            let sum = |js: &EventLoop<'_>| js.eval(&Source { text: "let s = 0; for (let i = 0; i < 1000; i++) s += i; s", file: "sum.js" }, ScriptKind::Classic).is_ok();
            tell.send([sum(&loops[1]), sum(&next), sum(&more)]).expect("listened to");
        });
    }));
    assert_eq!(told.recv(), Ok([true; 3]), "{name}");
    ended.expect_err("the scope reports the panic");
}

#[test]
fn a_panic_leaves_the_loops_of_other_threads_alone() {
    let ends: [(&str, Break); 3] = [
        ("enter", |js| js.enter(|_| panic!("on the first thread"))),
        ("a script", |js| drop(js.eval(&Source { text: "later.boom()", file: "boom.js" }, ScriptKind::Classic))),
        ("call", |js| drop(js.call(|_| panic!("on the first thread")))),
    ];
    for (name, end) in ends {
        the_rest_after(name, end);
    }
}

/// Waits for a ticket's answer without blocking on it.
fn taken<'p>(ticket: &mut j8executor::Ticket<'p>) -> Result<ScopeGlobal<'p, ValueBrand>, j8framework::Error> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(answer) = ticket.try_take() {
            return answer;
        }
        assert!(Instant::now() < end, "the ticket is answered in time");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn submitting_to_a_stuck_isolate_never_waits_and_its_exit_answers_every_ticket() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let stuck = set.spawn(Executor::default(), &Builtins);
        let other = set.spawn(Executor::default(), &Builtins);
        let mut spin = stuck.submit(&Source { text: "for (;;) {}", file: "spin.js" }, ScriptKind::Classic);
        let start = Instant::now();
        let mut script = stuck.submit(&Source { text: "1", file: "after.js" }, ScriptKind::Classic);
        let mut call = stuck.submit_call(|a| Ok((a.get_named(j8framework::Value::Object(a.context.global), "String")?, Vec::new())));
        assert!(start.elapsed() < Duration::from_secs(1), "submitting does not wait for the isolate");
        let mut fine = other.submit(&Source { text: "6 * 7", file: "other.js" }, ScriptKind::Classic);
        let answer = taken(&mut fine).expect("another isolate of the set goes on");
        assert_eq!(text(&other, &answer), "42");
        assert!(spin.try_take().is_none() && script.try_take().is_none() && call.try_take().is_none(), "nothing ends the loop yet");
        stuck.handle().exit();
        for (name, ticket) in [("the loop", &mut spin), ("a script", &mut script), ("a call", &mut call)] {
            assert!(matches!(taken(ticket), Err(j8framework::Error::Terminated)), "{name} is answered by the exit");
        }
    });
}

#[test]
fn a_submitted_call_runs_after_what_was_submitted_before_it() {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let lp = set.spawn(Executor::default(), &Builtins);
        let mut first = lp.submit(&Source { text: "globalThis.log = []; globalThis.note = (x) => log.push(x); for (let i = 0; i < 100000; i++);", file: "first.js" }, ScriptKind::Classic);
        let mut call = lp.submit_call(|a| {
            let note = a.get_named(j8framework::Value::Object(a.context.global), "note")?;
            Ok((note, vec![j8framework::Value::from(1.0)]))
        });
        let mut last = lp.submit(&Source { text: "note(2); log.join()", file: "last.js" }, ScriptKind::Classic);
        taken(&mut first).expect("the first script runs");
        taken(&mut call).expect("the call finds what the first script defined");
        assert_eq!(text(&lp, &taken(&mut last).expect("the last script runs")), "1,2");
        let failing = lp.submit_call(|a| Err(a.throw(j8framework::ErrorKind::Type, "no target")));
        assert!(lp.wait(failing).is_err(), "a target's error is the call's answer");
    });
}
