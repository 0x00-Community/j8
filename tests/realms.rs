//! Several realms in one isolate (ECMA-262 §9.3): each has its own global object and intrinsics, they share one
//! agent (the job queue, the well-known symbols and the `Symbol.for` registry), and a function runs in the realm it
//! was created in whoever calls it. The expected values are what Chrome 158 gives for the same code with
//! `createRealm()` replaced by a same-origin iframe's `contentWindow` (checked for every case but the one about
//! natives, which has no web counterpart).

use std::sync::Mutex;
use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, Platform, Pool, Scope, Source, Task, Value};
use j8platform::DefaultPlatform;

/// `createRealm()`: a new realm whose global gets the same function, returned as its global object
fn create_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let cx = a.create_realm(&Builtins);
    a.enter_realm(cx, install_lifetime)?;
    Ok(cx.global.into())
}

/// `realmOf(f)`: the realm a call to `f` runs in, as the number the isolate gave it
fn realm_of<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let f = args.first().copied().unwrap_or(Value::Undefined);
    a.call(f, Value::Undefined, &[])?;
    Ok(Value::Number(f64::from(LAST.lock().expect("unpoisoned").unwrap_or(u32::MAX))))
}

static LAST: Mutex<Option<u32>> = Mutex::new(None);

/// `here()`: records the running realm for `realmOf`
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn here<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    *LAST.lock().expect("unpoisoned") = Some(a.realm());
    Ok(Value::Number(f64::from(a.realm())))
}

fn install(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    for (name, f) in [("createRealm", create_realm as j8framework::NativeFn), ("realmOf", realm_of), ("here", here)] {
        let native = a.context.native(a.mc, f);
        a.set_named(a.context.global.into(), name, native.into())?;
    }
    Ok(())
}

fn executor<'p>(jit: bool) -> Executor<'p> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if jit {
        return Executor::default().with_tier(j8jit::Jit::from(0));
    }
    let _ = jit;
    Executor::default()
}

fn run<P: Platform>(platform: &P, jit: bool, steps: &[&str]) -> String {
    let executor = &executor(jit);
    let mut isolate = Isolate::new(platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, executor, install).expect("installed");
    let mut last = String::new();
    for (i, text) in steps.iter().enumerate() {
        let r = executor.eval(&mut isolate, &cx, &Source { text, file: "realms.js" });
        last = isolate.enter(&cx, executor, |a| match r {
            Ok(g) => {
                let v = a.local(&g);
                String::from(&**a.to_string(v).expect("ToString"))
            }
            Err(Error::Exception) => {
                let v = a.take_exception();
                format!("Uncaught {}", String::from(&**a.to_string(v).expect("ToString")))
            }
            Err(e) => panic!("step {i} is not a completion: {e}"),
        });
        if i % 2 == 1 {
            isolate.collect();
        }
    }
    last
}

const CASES: &[(&str, &[&str], &str)] = &[
    ("each realm has its own global", &["var r = createRealm(); r.eval('var x = 1'); [typeof x, r.x, r.globalThis === r, globalThis === r].join()"], "undefined,1,true,false"),
    (
        "each realm has its own intrinsics",
        &["var r = createRealm(); var a = r.eval('[]'); [r.Array === Array, a instanceof Array, a instanceof r.Array, Array.isArray(a), Object.getPrototypeOf(a) === r.Array.prototype].join()"],
        "false,false,true,true,true",
    ),
    (
        "a function runs in its own realm whoever calls it",
        &["var r = createRealm(); var f = r.eval('(function () { return [globalThis, []] })'); var [g, a] = f(); [g === r, a instanceof r.Array, a instanceof Array].join()"],
        "true,true,false",
    ),
    (
        "a Function made by another realm's constructor belongs to it",
        &["var r = createRealm(); [new r.Function('return globalThis')() === r, r.Function('return []')() instanceof r.Array].join()"],
        "true,true",
    ),
    ("indirect eval evaluates in the eval function's realm", &["var r = createRealm(); [(0, r.eval)('this') === r, (0, eval)('this') === globalThis].join()"], "true,true"),
    (
        "a built-in creates objects in its own realm",
        &[
            "var r = createRealm(); [r.JSON.parse('[]') instanceof r.Array, r.Array.prototype.map.call([1], x => x) instanceof r.Array, r.Object.keys({}) instanceof r.Array, r.Promise.resolve(1) instanceof r.Promise].join()",
        ],
        "true,true,true,true",
    ),
    (
        "an Array species from another realm is not used (ArraySpeciesCreate)",
        &["var r = createRealm(); var a = new r.Array(1, 2); [a.map(x => x) instanceof r.Array, Array.prototype.map.call(a, x => x) instanceof Array].join()"],
        "true,true",
    ),
    (
        "errors come from the realm that throws them",
        &[
            "var r = createRealm(); var out = []; try { r.eval('null.x') } catch (e) { out.push(e instanceof r.TypeError, e instanceof TypeError) } try { r.eval('(function () { null.x })')() } catch (e) { out.push(e instanceof r.TypeError) } try { null.x } catch (e) { out.push(e instanceof TypeError) } out.join()",
        ],
        "true,false,true,true",
    ),
    (
        "a callback runs in its own realm and the caller's realm comes back",
        &[
            "var r = createRealm(); var call = r.eval('(function (cb) { var inner = cb(); return [inner, globalThis] })'); var [inner, outer] = call(function () { return globalThis }); [inner === globalThis, outer === r, [] instanceof Array].join()",
        ],
        "true,true,true",
    ),
    (
        "throwing across realms restores the caller's realm",
        &[
            "var r = createRealm(); var thrower = r.eval('(function () { throw new Error(\"x\") })'); var n = 0; for (var i = 0; i < 50; i++) { try { thrower() } catch (e) { if (e instanceof r.Error && [] instanceof Array && globalThis.r === r) n++ } } n",
        ],
        "50",
    ),
    (
        "well-known symbols and the registry are shared",
        &["var r = createRealm(); [r.Symbol.iterator === Symbol.iterator, r.Symbol.for('k') === Symbol.for('k'), r.Symbol.keyFor(Symbol.for('k'))].join()"],
        "true,true,k",
    ),
    (
        "every realm feeds one job queue, in order",
        &[
            "var r = createRealm(); var log = []; Promise.resolve().then(() => log.push(1)); r.Promise.resolve().then(() => log.push(2)); r.eval('Promise.resolve()').then(() => log.push(3)); Promise.resolve().then(() => log.push(4)); 0",
            "log.join()",
        ],
        "1,2,3,4",
    ),
    (
        "a reaction job runs in its handler's realm",
        &["var r = createRealm(); var seen; r.eval('(function (p, set) { p.then(function () { set(globalThis) }) })')(Promise.resolve(), g => seen = g); 0", "seen === r"],
        "true",
    ),
    (
        "nested realms and a realm's own createRealm",
        &[
            "var r = createRealm(); var s = r.createRealm(); var t = r.eval('createRealm()'); [s === r, s === t, s.Array === r.Array, s.eval('[]') instanceof s.Array, t.eval('globalThis') === t].join()",
        ],
        "false,false,false,true,true",
    ),
    (
        "natives run in the realm that made them",
        &["var r = createRealm(); var mine = realmOf(here), theirs = realmOf(r.here), viaTheirs = r.realmOf(here); [mine === here(), theirs !== mine, viaTheirs === mine].join()"],
        "true,true,true",
    ),
    (
        "objects of a realm survive collections",
        &[
            "var r = createRealm(); var keep = []; for (var i = 0; i < 2000; i++) keep.push(r.eval('[' + i + ']')); 0",
            "var junk = []; for (var i = 0; i < 20000; i++) junk.push({ i }); 0",
            "[keep.length, keep.every((a, i) => a instanceof r.Array && a[0] === i), r.eval('[]') instanceof r.Array, [] instanceof Array].join()",
        ],
        "2000,true,true,true",
    ),
    (
        "a sloppy function binds this in its own realm",
        &[
            "var r = createRealm(); var f = new r.Function('return this'); var g = r.eval('(function () { return this })'); [f() === r, f.call(undefined) === r, g.call(null) === r, f.call(true) instanceof r.Boolean, f.call(1).constructor === r.Number, f.call({}) instanceof Object].join()",
        ],
        "true,true,true,true,true,true",
    ),
    (
        "the error for calling a class without new comes from the class's realm",
        &["var r = createRealm(); var C = r.eval('(class {})'); try { C() } catch (e) { [e instanceof r.TypeError, e instanceof TypeError].join() }"],
        "true,false",
    ),
    (
        "apply's error for a non-object argument list comes from apply's realm",
        &["var r = createRealm(); var f = new r.Function(); try { f.apply(null, 1) } catch (e) { [e instanceof r.TypeError, e instanceof TypeError].join() }"],
        "true,false",
    ),
    (
        "a constructor's fallback prototype comes from new.target's realm",
        &[
            "var r = createRealm(); var C = new r.Function(); C.prototype = null; var o = Reflect.construct(function () {}, [], C); var a = Reflect.construct(Array, [], C); var e = Reflect.construct(Error, [], C); [Object.getPrototypeOf(o) === r.Object.prototype, Object.getPrototypeOf(a) === r.Array.prototype, Object.getPrototypeOf(e) === r.Error.prototype].join()",
        ],
        "true,true,true",
    ),
    (
        "a getter from another realm runs there",
        &["var r = createRealm(); var o = r.eval('({ get g() { return globalThis } })'); var p = r.eval('new Proxy({}, { get() { return globalThis } })'); [o.g === r, p.anything === r].join()"],
        "true,true",
    ),
    (
        "generators and async functions resume in their realm",
        &[
            "var r = createRealm(); var gen = r.eval('(function* () { yield globalThis; yield [] })')(); var a = gen.next().value, b = gen.next().value; var seen; r.eval('(async function (set) { await 0; set(globalThis, []) })')((g, x) => seen = [g, x]); [a === r, b instanceof r.Array].join()",
            "[seen[0] === r, seen[1] instanceof r.Array].join()",
        ],
        "true,true",
    ),
];

fn check(jit: bool, label: &str) {
    let bad: Vec<String> = CASES
        .iter()
        .filter_map(|(what, steps, want)| {
            let got = run(&DefaultPlatform::default(), jit, steps);
            (got != *want).then(|| format!("[{label}] {what}\n  want: {want}\n  got:  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn realms_in_the_interpreter() {
    check(false, "interpreter");
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[test]
fn realms_with_the_jit_at_threshold_zero() {
    check(true, "jit");
}

/// Records the realm the unhandled-rejection hook runs in
#[derive(Default)]
struct Rejections {
    inner: DefaultPlatform,
    seen: Mutex<Vec<(u32, String)>>,
}

impl Pool for Rejections {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.inner.run(tasks);
    }
}

impl Platform for Rejections {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn wall_clock(&self) -> Duration {
        self.inner.wall_clock()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn unhandled_rejection<'scope>(&self, a: &mut Scope<'scope, '_>, _: j8framework::JsObject<'scope>, reason: Value<'scope>) {
        let text = a.to_string(reason).map_or_else(|_| String::from("?"), |s| String::from(&**s));
        self.seen.lock().expect("unpoisoned").push((a.realm(), text));
    }
}

#[test]
fn an_unhandled_rejection_is_reported_in_the_rejecting_realm() {
    let platform = Rejections::default();
    run(&platform, false, &["var r = createRealm(); Promise.reject('outer'); r.eval(\"Promise.reject('inner')\"); r.here()", "0"]);
    let seen = platform.seen.lock().expect("unpoisoned").clone();
    let realm = |text: &str| seen.iter().find(|(_, t)| t == text).map(|(r, _)| *r);
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(realm("outer"), Some(0), "{seen:?}");
    assert_eq!(realm("inner"), Some(1), "{seen:?}");
}

/// `forgetRealm(f)`: the isolate stops rooting the realm `f` belongs to
fn forget_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let f = args.first().and_then(|v| v.as_object()).ok_or_else(|| a.throw(j8framework::ErrorKind::Type, "forgetRealm takes a function"))?;
    let realm = a.function_realm(f)?;
    a.forget_realm(realm);
    Ok(Value::Undefined)
}

/// `forgetHere()`: the isolate stops rooting the running realm
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn forget_here<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let realm = a.realm();
    a.forget_realm(realm);
    Ok(Value::Undefined)
}

fn install_lifetime(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    install(a)?;
    for (name, f) in [("forgetRealm", forget_realm as j8framework::NativeFn), ("forgetHere", forget_here)] {
        let native = a.context.native(a.mc, f);
        a.set_named(a.context.global.into(), name, native.into())?;
    }
    Ok(())
}

fn text_of<'p>(
    isolate: &mut Isolate<'p>,
    cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>,
    executor: &Executor<'_>,
    r: Result<j8framework::ScopeGlobal<'p, j8framework::ValueBrand>, Error>,
) -> String {
    isolate.enter(cx, executor, |a| match r {
        Ok(g) => {
            let v = a.local(&g);
            String::from(&**a.to_string(v).expect("ToString"))
        }
        Err(Error::Exception) => {
            let v = a.take_exception();
            format!("Uncaught {}", String::from(&**a.to_string(v).expect("ToString")))
        }
        Err(e) => panic!("not a completion: {e}"),
    })
}

#[test]
fn a_forgotten_realm_lives_while_it_is_reachable_and_is_collected_after() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let executor = executor(jit);
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let cx = isolate.create_context(&Builtins);
        isolate.enter(&cx, &executor, install_lifetime).expect("installed");
        let r = executor.eval(&mut isolate, &cx, &Source { text: "var r = createRealm(); var f = r.eval('(function () { return [here(), []] })'); forgetRealm(f); 'ok'", file: "realms.js" });
        assert_eq!(text_of(&mut isolate, &cx, &executor, r), "ok");
        isolate.collect();
        isolate.enter(&cx, &executor, |a| {
            assert_eq!(a.realm_count(), 2, "jit {jit}: still reachable from the main realm's globals");
            assert!(!a.realm_rooted(1));
            assert!(a.realm_context(1).is_some());
        });
        let r = executor.eval(&mut isolate, &cx, &Source { text: "var [n, arr] = f(); [n, arr instanceof r.Array, arr instanceof Array, r.eval('[]') instanceof r.Array].join()", file: "realms.js" });
        assert_eq!(text_of(&mut isolate, &cx, &executor, r), "1,true,false,true", "jit {jit}: a forgotten realm's functions still run in it");
        let r = executor.eval(&mut isolate, &cx, &Source { text: "r = f = arr = n = undefined; 'dropped'", file: "realms.js" });
        assert_eq!(text_of(&mut isolate, &cx, &executor, r), "dropped");
        isolate.collect();
        isolate.enter(&cx, &executor, |a| {
            assert_eq!(a.realm_count(), 1, "jit {jit}: nothing reaches the forgotten realm any more");
            assert!(a.realm_context(1).is_none());
            assert_eq!(a.in_realm(1, |a| a.realm()), 0);
        });
    }
}

#[test]
fn a_function_alone_keeps_its_forgotten_realm() {
    let platform = DefaultPlatform::default();
    let executor = executor(false);
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, install_lifetime).expect("installed");
    let r = executor.eval(
        &mut isolate,
        &cx,
        &Source { text: "var f = createRealm().eval('(function () { return [here(), [] instanceof Array, typeof globalThis.createRealm].join() })'); forgetRealm(f); 'ok'", file: "realms.js" },
    );
    assert_eq!(text_of(&mut isolate, &cx, &executor, r), "ok");
    isolate.collect();
    let r = executor.eval(&mut isolate, &cx, &Source { text: "f()", file: "realms.js" });
    assert_eq!(text_of(&mut isolate, &cx, &executor, r), "1,true,function");
}

#[test]
fn forgotten_realms_do_not_pile_up() {
    let platform = DefaultPlatform::default();
    let executor = executor(false);
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, install_lifetime).expect("installed");
    let churn = "for (let i = 0; i < 60; i++) { const w = createRealm(); w.eval('var big = new Array(10000).fill(0).map((_, i) => ({ i }))'); forgetRealm(w.here) } 'ok'";
    // a collection clears the weak hold on a realm nothing reaches; the context itself goes in the next one
    let mut sizes = Vec::new();
    for _ in 0..5 {
        let r = executor.eval(&mut isolate, &cx, &Source { text: churn, file: "realms.js" });
        assert_eq!(text_of(&mut isolate, &cx, &executor, r), "ok");
        isolate.collect();
        isolate.collect();
        sizes.push(isolate.heap_used());
    }
    let (first, last) = (sizes[0], sizes[1..].iter().copied().max().expect("rounds"));
    isolate.enter(&cx, &executor, |a| assert_eq!(a.realm_count(), 1));
    // each realm holds 10000 objects (well over 100 KiB), so keeping them would grow the heap by megabytes a round;
    // what is left is the heap's page granularity
    assert!(last < first * 2, "the heap grew from {first} to {last} bytes over 300 forgotten realms: {sizes:?}");
}

#[test]
fn a_realm_forgotten_while_its_code_runs_stays_until_it_returns() {
    let platform = DefaultPlatform::default();
    let executor = executor(false);
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(core::num::NonZeroUsize::new(256 << 10).expect("nonzero")), ..CreateParams::default() });
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, install_lifetime).expect("installed");
    let before = isolate.gc_cycles();
    let text = "
        function churn() { let keep = null; for (let i = 0; i < 200000; i++) keep = { a: [i], s: 'x' + i }; return keep.a[0] }
        createRealm().eval(`(function (cb) {
            forgetHere();
            const inner = cb();
            let mine = null;
            for (let i = 0; i < 100000; i++) mine = [i];
            return [here(), inner, mine instanceof Array, Object.getPrototypeOf(mine) === Array.prototype].join();
        })`)(churn)";
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "realms.js" });
    assert_eq!(text_of(&mut isolate, &cx, &executor, r), "1,199999,true,true");
    assert!(isolate.gc_cycles() - before >= 3, "collections ran while the forgotten realm's code was on the stack");
    isolate.collect();
    isolate.enter(&cx, &executor, |a| assert_eq!(a.realm_count(), 1));
}

#[test]
fn the_host_word_is_per_realm() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, |a| {
        a.set_realm_host(7);
        let other = a.create_realm(&Builtins);
        let inner = a.enter_realm(other, |a| {
            assert_eq!(a.realm(), 1);
            a.set_realm_host(9);
            a.realm_host()
        });
        assert_eq!((a.realm(), a.realm_host(), inner), (0, 7, 9));
        assert_eq!(a.in_realm(1, |a| a.realm_host()), 9);
        assert_eq!(a.in_realm(j8framework::NO_REALM, |a| a.realm()), 0);
    });
}

thread_local! {
    static SWITCHES: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn note_switch(host: u64) {
    SWITCHES.with(|s| s.borrow_mut().push(host));
}

#[test]
fn the_realm_hook_follows_every_switch() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate
        .enter(&cx, &executor, |a| {
            install(a)?;
            a.set_realm_host(100);
            a.set_realm_hook(Some(note_switch));
            let other = a.create_realm(&Builtins);
            a.enter_realm(other, |a| {
                a.set_realm_host(101);
                install(a)
            })?;
            a.set_named(a.context.global.into(), "r", other.global.into())
        })
        .expect("set up");
    SWITCHES.with(|s| s.borrow_mut().clear());
    let r = executor.eval(&mut isolate, &cx, &Source { text: "var f = r.eval('(function (cb) { return cb() })'); f(() => r.here()) + ',' + here()", file: "realms.js" });
    let out = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r.expect("ran"));
        String::from(&**a.to_string(v).expect("ToString"))
    });
    assert_eq!(out, "1,0");
    let seen = SWITCHES.with(|s| s.borrow().clone());
    assert!(!seen.is_empty() && seen.iter().all(|h| *h == 100 || *h == 101), "{seen:?}");
    assert_eq!(seen.last(), Some(&100), "the hook ends on the realm that called in: {seen:?}");
    assert!(seen.windows(2).all(|w| w[0] != w[1]), "the hook only hears of changes: {seen:?}");
}

/// `caller()`: the realm of the code that called the script function calling this native
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn caller<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(a.frame_realm(1).map_or(Value::Number(-1.0), |r| Value::Number(f64::from(r))))
}

#[test]
fn a_native_can_find_the_realm_that_called_into_its_script() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    isolate
        .enter(&cx, &executor, |a| {
            install(a)?;
            let f = a.context.native(a.mc, caller);
            a.set_named(a.context.global.into(), "caller", f.into())
        })
        .expect("set up");
    let r = executor.eval(
        &mut isolate,
        &cx,
        &Source {
            text: "function post() { return caller() } var r = createRealm(); var fromChild = r.eval('(function (p) { return p() })')(post); [fromChild, post(), (() => post())()].join()",
            file: "realms.js",
        },
    );
    let out = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r.expect("ran"));
        String::from(&**a.to_string(v).expect("ToString"))
    });
    assert_eq!(out, "1,0,0");
}

/// `collections()`: how many collections the heap has run
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn collections<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(Value::Number(f64::from(u32::try_from(a.mc.generation()).unwrap_or(u32::MAX))))
}

#[test]
fn the_first_collection_after_a_realm_is_forgotten_frees_it() {
    let platform = DefaultPlatform::default();
    let executor = executor(false);
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(core::num::NonZeroUsize::new(1 << 20).expect("nonzero")), ..CreateParams::default() });
    let cx = isolate.create_context(&Builtins);
    isolate
        .enter(&cx, &executor, |a| {
            install_lifetime(a)?;
            let native = a.context.native(a.mc, collections);
            a.set_named(a.context.global.into(), "collections", native.into())
        })
        .expect("installed");
    let text = "var w = createRealm(); var fill = new w.Function('globalThis.keep = []; for (let i = 0; i < 20000; i++) keep.push({ i })'); fill(); 'ok'";
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "realms.js" });
    assert_eq!(text_of(&mut isolate, &cx, &executor, r), "ok");
    // a full collection: the realm's objects are old now, and the heap's next automatic collections are young ones
    isolate.collect();
    for text in ["forgetRealm(fill); w = fill = undefined; 'ok'", "const before = collections(); while (collections() === before) ({ at: before }); 'ok'"] {
        let r = executor.eval(&mut isolate, &cx, &Source { text, file: "realms.js" });
        assert_eq!(text_of(&mut isolate, &cx, &executor, r), "ok");
    }
    isolate.enter(&cx, &executor, |a| assert_eq!(a.realm_count(), 1, "the one collection that ran after it was forgotten freed it"));
}

/// WeakRef targets kept to the end of the job and FinalizationRegistries are the agent's (ECMA-262 §9.7, §9.10), not
/// a realm's. When a collection runs is up to the engine, so Chrome cannot check this case.
#[test]
fn weak_references_and_finalization_are_the_agents_across_realms() {
    for jit in [false, true] {
        // the run collects after every second step: the WeakRef's target is kept until its job ends, then goes; the
        // registry made in the other realm runs its cleanup there once its target is gone
        let got = run(
            &DefaultPlatform::default(),
            jit,
            &[
                "var r = createRealm(); var seen = []; \
                 var fr = r.eval('(function (push) { return new FinalizationRegistry(h => push([h, here(), [] instanceof Array].join())) })')(x => seen.push(x)); \
                 (function () { fr.register(new r.Object(), 'gone') })(); \
                 var wr = new r.WeakRef(new r.Object()); var kept = wr.deref() !== undefined; [kept, wr instanceof r.WeakRef].join()",
                "0",
                "0",
                "[seen.join(';'), wr.deref() === undefined].join('|')",
            ],
        );
        assert_eq!(got, "gone,1,true|true", "jit {jit}");
    }
}

/// A tier that compiles nothing and counts what the interpreter offers it (function entries, loop back edges)
#[derive(Clone, Default)]
struct Counting(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Counting {
    fn offered(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl j8executor::Tier for Counting {
    fn enter(&self, _: &mut j8executor::Entry<'_, '_, '_, '_, '_>) -> j8executor::Tiered {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        j8executor::Tiered::Interpret
    }
    fn osr(&self, _: &mut j8executor::Entry<'_, '_, '_, '_, '_>, _: usize) -> j8executor::Tiered {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        j8executor::Tiered::Interpret
    }
    fn resume(&self, _: &mut j8executor::Entry<'_, '_, '_, '_, '_>, _: usize) -> j8executor::Tiered {
        j8executor::Tiered::Interpret
    }
    /// Offered every function as it is entered, not every 64th call
    fn eager(&self) -> bool {
        true
    }
    fn call<'scope>(&self, _: &Executor, _: &mut Scope<'scope, '_>, _: j8framework::FuncId, _: Value<'scope>, _: Value<'scope>, _: &[Value<'scope>]) -> Option<Result<Value<'scope>, Error>> {
        None
    }
}

const HOT: &str = "(function () { function f(x) { return x + 1 } let s = 0; for (let i = 0; i < 10; i++) s = f(s); return s })()";

/// How much running HOT in `cx` offers the tier
fn offered<'p>(tier: &Counting, executor: &Executor<'p>, isolate: &mut Isolate<'p>, cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>) -> usize {
    let before = tier.offered();
    executor.eval(isolate, cx, &Source { text: HOT, file: "hot.js" }).expect("ran");
    tier.offered() - before
}

#[test]
fn the_compiled_tier_stays_on_for_contexts_of_their_own_agents_and_goes_off_for_a_second_realm_of_one() {
    let platform = DefaultPlatform::default();
    let tier = Counting::default();
    let executor = Executor::default().with_tier(tier.clone());
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let first = isolate.create_context(&Builtins);
    assert!(offered(&tier, &executor, &mut isolate, &first) > 0, "one realm: functions go to the tier");
    let second = isolate.create_context(&Builtins);
    assert!(offered(&tier, &executor, &mut isolate, &second) > 0, "a context of an agent of its own keeps the tier, as before realms");
    assert!(offered(&tier, &executor, &mut isolate, &first) > 0);
    isolate.enter(&second, &executor, install).expect("installed");
    executor.eval(&mut isolate, &second, &Source { text: "createRealm().eval('1 + 1')", file: "realm.js" }).expect("ran");
    assert_eq!(offered(&tier, &executor, &mut isolate, &second), 0, "a second realm of one agent loaded code: everything runs in the interpreter");
    assert_eq!(offered(&tier, &executor, &mut isolate, &first), 0);
}
