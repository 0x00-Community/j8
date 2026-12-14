use std::cell::RefCell;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use j8binding::{FromJs, IntoJs, Shared};
use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{AsyncJob, CreateParams, Error, ErrorKind, Isolate, NativeFn, Scope, ScriptKind, Settle, Source, Value, ValueKind};
use j8lockfree::Oneshot;

use super::{Capture, HOST_262, TIMEOUT};

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

struct Host {
    origin: Instant,
    reports: Sender<String>,
    asynchronous: bool,
    role: Role,
}

enum Role {
    Main { incoming: Receiver<String>, workers: Vec<Agent> },
    Worker { incoming: Receiver<Broadcast>, shutdown: Option<Sender<()>> },
}

struct Agent {
    mailbox: Sender<Broadcast>,
    thread: JoinHandle<Result<(), String>>,
    shutdown: Option<Sender<()>>,
}

#[derive(Clone)]
enum Id {
    Int(i32),
    Big(String),
}

struct Broadcast {
    buffer: Shared,
    id: Id,
    delivered: Sender<()>,
}

pub(super) fn params(allow_atomics_wait: bool) -> CreateParams {
    // J8_TEST262_COLLECT_THRESHOLD=<bytes>: collect after every so many bytes allocated, to stress the collector
    let collect_threshold = std::env::var(super::COLLECT_THRESHOLD_ENV).ok().and_then(|v| v.parse().ok()).and_then(std::num::NonZeroUsize::new);
    CreateParams { allow_atomics_wait, collector_threads: Some(std::num::NonZeroUsize::MIN), collect_threshold, ..CreateParams::default() }
}

// $262.gc: a full collection at the script's next safepoint (a native cannot collect itself: its caller's frame is raw)
#[expect(clippy::unnecessary_wraps, reason = "a native function's signature")]
fn gc<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    a.stop.request_full_collect();
    Ok(Value::Undefined)
}

pub(super) fn install_gc(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    let function = a.context.native(a.mc, gc);
    a.set_named(a.context.global.into(), "__j8Test262Gc", function.into())
}

fn error(a: &mut Scope<'_, '_>, message: &str) -> Error {
    a.throw(ErrorKind::Error, message)
}

fn arg<'scope>(args: &[Value<'scope>], index: usize) -> Value<'scope> {
    args.get(index).copied().unwrap_or(Value::Undefined)
}

fn attach<'scope>(a: &mut Scope<'scope, '_>, worker: bool) -> Result<Value<'scope>, Error> {
    let agent = a.object();
    let methods: &[(&str, NativeFn)] =
        if worker { &[("receiveBroadcast", receive), ("report", report), ("leaving", leaving)] } else { &[("start", start), ("broadcast", broadcast), ("getReport", get_report)] };
    for &(name, native) in methods.iter().chain(&[("sleep", sleep as NativeFn), ("monotonicNow", now as NativeFn)]) {
        let function = a.context.native(a.mc, native);
        a.set_named(agent.into(), name, function.into())?;
    }
    Ok(agent.into())
}

pub(super) fn install_main(a: &mut Scope<'_, '_>, asynchronous: bool) -> Result<(), Error> {
    let (reports, incoming) = mpsc::channel();
    HOST.set(Some(Host { origin: Instant::now(), reports, asynchronous, role: Role::Main { incoming, workers: Vec::new() } }));
    let agent = attach(a, false)?;
    a.set_named(a.context.global.into(), "__j8Test262Agent", agent)?;
    if asynchronous {
        let timer = a.context.native(a.mc, timer);
        a.set_named(a.context.global.into(), "__j8Test262Timer", timer.into())?;
    }
    Ok(())
}

pub(super) const TIMERS: &str =
    "((timer) => { globalThis.setTimeout = (callback, ms, ...args) => timer(ms).then(() => callback(...args)); })(globalThis.__j8Test262Timer); delete globalThis.__j8Test262Timer;\n";

#[expect(clippy::needless_pass_by_value, reason = "the error is consumed")]
fn thrown(a: &mut Scope<'_, '_>, code: Error) -> String {
    if matches!(code, Error::Exception) {
        let value = a.take_exception();
        return a.to_string(value).map_or_else(|_| String::from("unknown JS exception"), |s| String::from(&**s));
    }
    format!("{code:?}")
}

pub(super) fn eval(loop_: &EventLoop<'_>, src: &Source<'_>, kind: ScriptKind) -> Result<(), String> {
    loop_.eval(src, kind).map(|_| ()).map_err(|e| loop_.enter(move |a| thrown(a, e)))
}

pub(super) fn run(loop_: &EventLoop<'_>) -> Result<(), String> {
    loop_.run().map_err(|e| loop_.enter(move |a| thrown(a, e)))
}

fn install_worker(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    let agent = attach(a, true)?;
    a.set_named(a.context.global.into(), "__j8Test262Agent", agent)
}

pub(super) fn finish_main(join: bool) -> Result<(), String> {
    let Some(Host { role: Role::Main { workers, .. }, .. }) = HOST.take() else { return Ok(()) };
    for worker in &workers {
        if let Some(shutdown) = &worker.shutdown {
            let _ = shutdown.send(());
        }
    }
    let mut failure = None;
    for Agent { mailbox, thread, .. } in workers {
        drop(mailbox);
        if join {
            match thread.join() {
                Ok(Ok(())) => {}
                Ok(Err(message)) => {
                    failure.get_or_insert(message);
                }
                Err(_) => {
                    failure.get_or_insert_with(|| "an agent panicked".into());
                }
            }
        }
    }
    failure.map_or(Ok(()), Err)
}

#[expect(clippy::needless_pass_by_value, reason = "the worker owns its channels")]
fn run_async_worker(host: Host, platform: &Capture, bootstrap: &Source<'_>, script: &Source<'_>, ready: mpsc::SyncSender<()>, exit: Receiver<()>) -> Result<(), String> {
    let Role::Worker { shutdown: Some(shutdown), .. } = &host.role else { unreachable!() };
    let shutdown = shutdown.clone();
    let (signal, released) = Oneshot::new();
    thread::scope(|threads| {
        let watchdog = threads.spawn(move || {
            let expired = exit.recv_timeout(TIMEOUT).is_err();
            signal.send(());
            expired
        });
        let status = EventLoopSet::scope(platform, std::num::NonZeroUsize::MIN, |set| {
            let worker = set.spawn_with_params(Executor::default(), &Builtins, params(true));
            worker
                .enter(move |a| {
                    HOST.set(Some(host));
                    install_worker(a)?;
                    let promise = a.new_promise();
                    let (resolve, reject) = a.promise_resolvers(promise);
                    let lifetime = async move {
                        released.await;
                        let settle: Settle = Box::new(|_| Ok(Value::Undefined));
                        settle
                    };
                    let job = AsyncJob::new(a.global(resolve.into()), a.global(reject.into()), Box::pin(lifetime));
                    a.spawn(job).map_err(|_| error(a, "worker event loop cannot host its lifetime"))
                })
                .map_err(|e| format!("install worker agent: {e:?}"))?;
            eval(&worker, bootstrap, ScriptKind::Classic)?;
            ready.send(()).map_err(|e| e.to_string())?;
            eval(&worker, script, ScriptKind::Classic)?;
            run(&worker)?;
            platform.failure().map_or(Ok(()), Err)
        });
        let _ = shutdown.send(());
        let expired = watchdog.join().map_err(|_| "worker watchdog panicked".to_owned())?;
        status.and_then(|()| if expired { Err("worker did not leave before its deadline".to_owned()) } else { Ok(()) })
    })
}

fn start<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let src = String::from(&**a.to_string(arg(args, 0))?);
    let (origin, reports, asynchronous) = HOST.with_borrow(|host| {
        let host = host.as_ref().expect("Test262 agent host is installed");
        (host.origin, host.reports.clone(), host.asynchronous)
    });
    let (mailbox, inbox) = mpsc::channel();
    let (ready, entered) = mpsc::sync_channel(0);
    let (shutdown, until_shutdown) = mpsc::channel();
    let worker_shutdown = asynchronous.then(|| shutdown.clone());
    let thread = thread::Builder::new()
        .name("test262-agent".into())
        .spawn(move || {
            let platform = Capture { start: origin, lines: std::sync::Mutex::default() };
            let host = Host { origin, reports, asynchronous, role: Role::Worker { incoming: inbox, shutdown: worker_shutdown } };
            let bootstrap = Source { text: HOST_262, file: "[agent host]" };
            let script = Source { text: &src, file: "[agent]" };
            if asynchronous {
                return run_async_worker(host, &platform, &bootstrap, &script, ready, until_shutdown);
            }
            HOST.set(Some(host));
            let mut isolate = Isolate::new(&platform, params(true));
            let engine = Executor::default();
            let context = isolate.create_context(&Builtins);
            isolate.enter(&context, &engine, install_worker).map_err(|e| format!("install worker agent: {e:?}"))?;
            engine.eval(&mut isolate, &context, &bootstrap).map_err(|e| format!("compile worker host: {e:?}"))?;
            ready.send(()).map_err(|e| e.to_string())?;
            match engine.eval(&mut isolate, &context, &script) {
                Ok(_) => Ok(()),
                Err(e) => Err(format!("worker: {}", isolate.enter(&context, &engine, |a| thrown(a, e)))),
            }
        })
        .map_err(|e| error(a, &e.to_string()))?;
    entered.recv_timeout(TIMEOUT).map_err(|e| error(a, &format!("starting agent: {e}")))?;
    HOST.with_borrow_mut(|host| {
        let Role::Main { workers, .. } = &mut host.as_mut().unwrap().role else { unreachable!() };
        workers.push(Agent { mailbox, thread, shutdown: asynchronous.then_some(shutdown) });
    });
    Ok(Value::Undefined)
}

fn broadcast<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let buffer = Shared::from_js(a, arg(args, 0))?;
    let id = match arg(args, 1).kind() {
        ValueKind::BigInt(_) => Id::Big(a.to_bigint(arg(args, 1))?.to_string()),
        _ => Id::Int(a.to_int32(arg(args, 1))?),
    };
    let (delivered, received) = mpsc::channel();
    let count = HOST
        .with_borrow(|host| {
            let Role::Main { workers, .. } = &host.as_ref().unwrap().role else { unreachable!() };
            for worker in workers {
                worker.mailbox.send(Broadcast { buffer: buffer.clone(), id: id.clone(), delivered: delivered.clone() }).map_err(|_| "the worker exited before broadcast")?;
            }
            Ok(workers.len())
        })
        .map_err(|message| error(a, message))?;
    drop(delivered);
    for _ in 0..count {
        received.recv_timeout(TIMEOUT).map_err(|e| error(a, &format!("broadcast: {e}")))?;
    }
    Ok(Value::Undefined)
}

fn receive<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let callback = arg(args, 0);
    if !a.is_callable(callback) {
        return Err(a.throw(ErrorKind::Type, "receiveBroadcast requires a callback"));
    }
    let Broadcast { buffer, id, delivered } = HOST
        .with_borrow(|host| {
            let Role::Worker { incoming, .. } = &host.as_ref().unwrap().role else { unreachable!() };
            incoming.recv_timeout(TIMEOUT)
        })
        .map_err(|e| error(a, &format!("receiveBroadcast: {e}")))?;
    delivered.send(()).map_err(|e| error(a, &format!("receiveBroadcast: {e}")))?;
    let value = buffer.into_js(a)?;
    let id = match id {
        Id::Int(id) => Value::from(f64::from(id)),
        Id::Big(id) => a.bigint(Scope::parse_bigint(&id).expect("a serialized BigInt")),
    };
    a.call(callback, Value::Undefined, &[value, id])
}

fn report<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let message = String::from(&**a.to_string(arg(args, 0))?);
    HOST.with_borrow(|host| host.as_ref().unwrap().reports.send(message)).map_err(|e| error(a, &format!("report: {e}")))?;
    Ok(Value::Undefined)
}

fn get_report<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    match HOST.with_borrow(|host| {
        let Role::Main { incoming, .. } = &host.as_ref().unwrap().role else { unreachable!() };
        incoming.try_recv()
    }) {
        Ok(line) => Ok(a.string(&line).into()),
        Err(TryRecvError::Empty) => Ok(Value::Null),
        Err(e) => Err(error(a, &format!("getReport: {e}"))),
    }
}

fn sleep<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let millis = a.to_number(arg(args, 0))?.max(0.0);
    let duration = Duration::try_from_secs_f64(millis / 1_000.0).map_err(|e| error(a, &format!("sleep: {e}")))?;
    thread::sleep(duration);
    Ok(Value::Undefined)
}

fn timer<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let millis = a.to_number(arg(args, 0))?.max(0.0);
    let duration = Duration::try_from_secs_f64(millis / 1_000.0).map_err(|e| error(a, &format!("setTimeout: {e}")))?;
    let (promise, _) = a.after(duration, true)?;
    Ok(promise.into())
}

#[expect(clippy::unnecessary_wraps, reason = "a native function's signature")]
fn now<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let elapsed = HOST.with_borrow(|host| host.as_ref().unwrap().origin.elapsed().as_secs_f64());
    Ok(Value::from(elapsed * 1_000.0))
}

#[expect(clippy::unnecessary_wraps, reason = "a native function's signature")]
fn leaving<'scope>(_: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    HOST.with_borrow_mut(|host| {
        let Role::Worker { incoming, shutdown } = &mut host.as_mut().unwrap().role else { unreachable!() };
        let (_, closed) = mpsc::channel();
        *incoming = closed;
        if let Some(shutdown) = shutdown.take() {
            let _ = shutdown.send(());
        }
    });
    Ok(Value::Undefined)
}
