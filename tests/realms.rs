//! Several realms in one isolate (ECMA-262 §9.3): each has a global object and intrinsics of its own, they share one agent (the job queue, the well-known
//! symbols and the `Symbol.for` registry), and a function runs in the realm it was made in whoever calls it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{ContextBrand, CreateParams, Error, Isolate, NativeFn, Platform, Pool, Scope, ScopeGlobal, Source, Task, Value};
use j8platform::DefaultPlatform;

/// `createRealm()`: the global object of a new realm that has the natives below too.
fn create_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let cx = a.create_realm(&Builtins);
    a.enter_realm(cx, install)?;
    Ok(cx.global.into())
}

/// `realmOf(f)`: what `f` returns, called from this native.
fn realm_of<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    a.call(args[0], Value::Undefined, &[])
}

/// `here()`: the number of the running realm.
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn here<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(Value::Number(f64::from(a.realm())))
}

/// `caller()`: the realm of the code that called the function calling this.
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn caller<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(Value::Number(a.frame_realm(1).map_or(-1.0, f64::from)))
}

fn install(a: &mut Scope<'_, '_>) -> Result<(), Error> {
    for (name, f) in [("createRealm", create_realm as NativeFn), ("realmOf", realm_of), ("here", here), ("caller", caller)] {
        let native = a.context.native(a.mc, f);
        a.set_named(a.context.global.into(), name, native.into())?;
    }
    Ok(())
}

fn executor<'p>(jit: bool) -> Executor<'p> {
    #[cfg(all(feature = "jit", any(target_arch = "x86_64", target_arch = "aarch64")))]
    if jit {
        return Executor::default().with_tier(j8jit::Jit::from(0));
    }
    let _ = jit;
    Executor::default()
}

struct Js<'p> {
    executor: Executor<'p>,
    isolate: Isolate<'p>,
    cx: ScopeGlobal<'p, ContextBrand>,
}

impl<'p> Js<'p> {
    fn new(platform: &'p dyn Platform, executor: Executor<'p>, params: CreateParams) -> Self {
        let mut isolate = Isolate::new(platform, params);
        let cx = isolate.create_context(&Builtins);
        isolate.enter(&cx, &executor, install).expect("installed");
        Self { executor, isolate, cx }
    }

    /// What `text` gives, as a string.
    fn eval(&mut self, text: &str) -> String {
        let r = self.executor.eval(&mut self.isolate, &self.cx, &Source { text, file: "realms.js" });
        self.isolate.enter(&self.cx, &self.executor, |a| {
            let (prefix, v) = match r {
                Ok(g) => ("", a.local(&g)),
                Err(Error::Exception) => ("Uncaught ", a.take_exception()),
                Err(e) => panic!("not a completion: {e}"),
            };
            format!("{prefix}{}", &**a.to_string(v).expect("ToString"))
        })
    }

    fn enter<R>(&mut self, f: impl for<'scope> FnOnce(&mut Scope<'scope, '_>) -> R) -> R {
        self.isolate.enter(&self.cx, &self.executor, f)
    }
}

/// What the last of `steps` gives; the heap is collected after each.
fn run(platform: &dyn Platform, jit: bool, steps: &[&str]) -> String {
    let mut js = Js::new(platform, executor(jit), CreateParams::default());
    let mut last = String::new();
    for text in steps {
        last = js.eval(text);
        js.isolate.collect();
    }
    last
}

/// Down to the mark, the expected values are what Chrome 158 gave for the same code with `createRealm()` replaced by the `contentWindow` of an iframe of
/// the same origin.
const CASES: &[(&str, &[&str], &str)] = &[
    ("each realm has its own global", &["var r = createRealm(); r.eval('var x = 1'); [typeof x, r.x, r.globalThis === r, globalThis === r].join()"], "undefined,1,true,false"),
    (
        "each realm has its own intrinsics",
        &["var r = createRealm(); var a = r.eval('[]'); [r.Array === Array, a instanceof Array, a instanceof r.Array, Array.isArray(a), Object.getPrototypeOf(a) === r.Array.prototype].join()"],
        "false,false,true,true,true",
    ),
    (
        "a function called by name, and without one, gets its own realm's global",
        &[
            "var r = createRealm(); var f = r.eval('(function () { return this })'); var s = r.eval('(function () { \"use strict\"; return this })'); function own() { return this; }",
            "var n = [0, 0, 0, 0]; for (let i = 0; i < 400; i++) { const g = f; n[0] += f() === r; n[1] += g() === r; n[2] += s() === undefined; n[3] += own() === globalThis; } n.join()",
        ],
        "400,400,400,400",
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
    // From here on they are the specification's, not checked in a browser
    (
        "a native of another realm calls back into this one",
        &[
            "var r = createRealm(); var g = []; var cmp = function (a, b) { g.push(this === globalThis, [] instanceof Array); return a - b }; var s = r.Array.prototype.sort.call([3, 1, 2], cmp); [s, g.every(x => x)].join()",
        ],
        "1,2,3,true",
    ),
    (
        "compiled code calls the natives of a realm that has no code yet",
        &[
            "var r = createRealm(); function get(o, k) { try { return o.get(k) } catch (e) { return e } } function push(o, x) { try { return o.push(x) } catch (e) { return e } } function test(x, s) { try { return x.test(s) } catch (e) { return e } }
             var m = new r.Map([[1, 2]]), l = new r.Array(), x = new r.RegExp('a'); for (var i = 0; i < 200; i++) { get(m, 1); push(l, i); test(x, 'a') } 0",
            "var bad = { get: r.Map.prototype.get }, full = Object.freeze(r.Array.of(1)), odd = { test: r.RegExp.prototype.test, exec: 1 }; [get(bad, 1), push(full, 1), test(odd, 'a')].map(e => [e instanceof r.TypeError, e instanceof TypeError]).join(';')",
        ],
        "true,false;true,false;true,false",
    ),
    (
        "code compiled before the second realm runs on in its own",
        &[
            "function hot(o) { return o.make() } function own() { return [] } var o = { make: own }; for (var i = 0; i < 100; i++) hot(o); var r = createRealm(); 0",
            "o.make = r.eval('(function () { return [] })'); var a = hot(o); var theirs = r.eval('(function (f) { return f() })'); [a instanceof r.Array, theirs(own) instanceof Array, hot({ make: own }) instanceof Array].join()",
        ],
        "true,true,true",
    ),
    (
        "a realm made and used by a function on the stack",
        &["function f(n) { var out = 0; for (var i = 0; i < n; i++) { var r = createRealm(); if (r.eval('[]') instanceof r.Array && [] instanceof Array && here() === 0) out++ } return out } f(5)"],
        "5",
    ),
    (
        "a function called through apply, bind and a proxy runs in its realm",
        &[
            "var r = createRealm(); var f = r.eval('(function () { return this === globalThis && [] })'); [f.apply(), f.bind()(), new Proxy(f, {})(), Function.prototype.call.call(f)].every(x => x instanceof r.Array)",
        ],
        "true",
    ),
    (
        "a service of Intl takes its fallback prototype from the realm of new.target",
        &["var r = createRealm(); var C = new r.Function(); C.prototype = null; ['Collator', 'NumberFormat', 'PluralRules'].every(k => { var o = Object.getPrototypeOf(Reflect.construct(Intl[k], [], C)); return o === r.Intl[k].prototype && Object.getPrototypeOf(new Intl[k]()) === Intl[k].prototype })"],
        "true",
    ),
    (
        "new.target is a proxy revoked while its prototype is read",
        &[
            "function made(k, realm, result) { var { proxy, revoke } = Proxy.revocable(new realm.Function(), { get(t, p) { if (p === 'prototype') { revoke(); return result } return t[p] } }); try { return Object.getPrototypeOf(Reflect.construct(Intl[k], [], proxy)) } catch (e) { return e } }
             var r = createRealm(), kinds = ['Collator', 'NumberFormat', 'PluralRules'], p = {}; 0",
            "var all = kinds.every(k => [globalThis, r].every(realm => made(k, realm, null) instanceof TypeError && made(k, realm, 1) instanceof TypeError && made(k, realm, p) === p && made(k, realm, Object.prototype) === Object.prototype)); 0",
            "var after = [all]; try { null.x } catch (e) { after.push(e instanceof TypeError) } made('Collator', r, p); after.push([3, 1].sort().join('') === '13', new Intl.Collator().compare('a', 'b') === -1); var last = made('Collator', r, p) === p; after.concat(last).join()",
        ],
        "true,true,true,true,true",
    ),
    (
        "a derived constructor that returns wrongly throws in the realm of its caller",
        &[
            "var r = createRealm(); var kinds = [], kind = e => [r.TypeError, r.ReferenceError, TypeError, ReferenceError].findIndex(E => e instanceof E);
             var text = '[class extends Object { constructor() {} }, class extends Object { constructor() { super(); return 1 } }, class extends Object { constructor() { try { return } catch (e) { return {} } } }, class extends Object { constructor() { this.x } }]';
             var theirs = r.eval(text), mine = eval(text); var make = r.eval('(function (C) { return new C() })'); 0",
            "for (var C of theirs) { try { new C() } catch (e) { kinds.push(kind(e)) } try { Reflect.construct(C, []) } catch (e) { kinds.push(kind(e)) } try { [1].map(() => new C()) } catch (e) { kinds.push(kind(e)) } } for (var C of mine) { try { make(C) } catch (e) { kinds.push(kind(e)) } try { new C() } catch (e) { kinds.push(kind(e)) } } kinds.push([] instanceof Array); kinds.join()",
        ],
        "3,3,3,2,2,2,3,3,3,1,1,1,1,3,0,2,1,3,3,3,true",
    ),
    (
        "RegExp called with a regular expression of another realm copies it",
        &["var r = createRealm(); var mine = /a/g, theirs = r.eval('/a/g'); [RegExp(mine) === mine, r.RegExp(theirs) === theirs, RegExp(theirs) === theirs, r.RegExp(mine) === mine, String(RegExp(theirs))].join()"],
        "true,true,false,false,/a/g",
    ),
    (
        "RegExp.prototype.compile takes what its realm's RegExp made",
        &[
            "var r = createRealm(); var compile = (R, x) => { try { return String(R.prototype.compile.call(x, 'b')) } catch (e) { return [e instanceof TypeError, e instanceof r.TypeError].join('') } };
             [compile(RegExp, /a/), compile(RegExp, new RegExp('a')), compile(RegExp, r.eval('/a/')), compile(r.RegExp, r.eval('/a/')), compile(r.RegExp, /a/), compile(r.RegExp, new r.RegExp('a')), compile(RegExp, new (class extends RegExp {})('a')), compile(RegExp, Reflect.construct(RegExp, ['a'], r.RegExp))].join()",
        ],
        "/b/,/b/,truefalse,/b/,falsetrue,/b/,truefalse,truefalse",
    ),
    (
        "a hot function called back by a native of a realm without code runs in its own",
        &[
            "var r = createRealm(), bad = 0; function cmp(a, b) { if (this !== globalThis || !([] instanceof Array)) bad++; return a - b } function strict(x) { 'use strict'; if (!({} instanceof Object)) bad++; return x } for (var i = 0; i < 300; i++) { [3, 1, 2].sort(cmp); [1, 2, 3].map(strict) } bad",
            "for (var i = 0; i < 300; i++) { r.Array.prototype.sort.call([3, 1, 2], cmp); r.Array.prototype.map.call([1, 2, 3], strict); } [bad, r.Array.prototype.map.call([1], strict) instanceof r.Array].join()",
        ],
        "0,true",
    ),
    (
        "a ShadowRealm shares no object: primitives cross, functions are wrapped, and what is thrown becomes a TypeError of the caller",
        &[
            "var s = new ShadowRealm(); var kind = f => { try { return String(f()) } catch (e) { return [Object.getPrototypeOf(e) === TypeError.prototype, Object.getPrototypeOf(e) === SyntaxError.prototype].join('') } };
             s.evaluate('var x = 1; let hidden = 2; globalThis.y = 3'); var f = s.evaluate('(function add(a, b, c) { return a + b + (this === globalThis) })');
             var first = [s.evaluate('x + y'), typeof x, typeof y, s.evaluate('typeof hidden'), s.evaluate('Symbol.iterator') === Symbol.iterator, f(1, 2), f.length, f.name, Object.getPrototypeOf(f) === Function.prototype, 'prototype' in f, f !== s.evaluate('add => add')].join()",
            "[() => s.evaluate('({})'), () => s.evaluate('throw 1'), () => s.evaluate('null.x'), () => s.evaluate('('), () => s.evaluate(1), () => f({}), () => f.call({}), () => new f(), () => s.evaluate('() => []')(), () => ShadowRealm(), () => s.evaluate.call({}, '1'), () => s.evaluate('let x = 1')].map(kind).join() + '|' + first",
        ],
        "truefalse,truefalse,truefalse,falsetrue,truefalse,truefalse,truefalse,truefalse,truefalse,truefalse,truefalse,undefined|4,undefined,undefined,undefined,true,4,3,add,true,false,true",
    ),
    (
        "functions cross a ShadowRealm both ways",
        &[
            "var s = new ShadowRealm(), seen = []; var apply = s.evaluate('(f, x) => { const r = f(y => y * 2, x); globalThis.kept = f; return [typeof r, r(1), Object.getPrototypeOf(f) === Function.prototype, f.name, f.length].join() }');
             function mine(g, x) { seen.push(g(x), g instanceof Function, this === globalThis); return n => n + x } var first = apply(mine, 20) + '|' + seen",
            "seen = []; [first, s.evaluate('kept(z => z, 5)(6)'), seen].join('|')",
        ],
        "function,21,true,mine,2|40,true,true|11|5,true,true",
    ),
    (
        "the name and length a wrapped function takes",
        &[
            "var s = new ShadowRealm(); var get = (text) => { try { var f = s.evaluate(text); return [f.name, f.length, Object.getOwnPropertyDescriptor(f, 'length').writable].join(':') } catch (e) { return e instanceof TypeError } };
             ['Object.defineProperty(() => 1, \"name\", { value: 7 })', 'Object.defineProperty(() => 1, \"length\", { value: -3 })', 'Object.defineProperty(() => 1, \"length\", { value: Infinity })', 'Object.defineProperty(() => 1, \"length\", { value: 2.7 })', 'Object.defineProperty(() => 1, \"length\", { get() { throw 1 } })', 'Proxy.revocable(() => 1, {}).proxy', '(() => { const r = Proxy.revocable(() => 1, {}); r.revoke(); return r.proxy })()'].map(get).join()",
        ],
        ":0:false,:0:false,:Infinity:false,:2:false,true,:0:false,true",
    ),
    (
        "the caller of a function is found from a native",
        &["function post() { return caller() } var r = createRealm(); var fromChild = r.eval('(function (p) { return p() })')(post); [fromChild, post(), (() => post())()].join()"],
        "1,0,0",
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

/// Answers every import with a module that exports what it sees, and notes the realm a rejection is reported in.
#[derive(Default)]
struct Host {
    inner: DefaultPlatform,
    rejected: RefCell<Vec<(u32, String)>>,
}

// SAFETY: these tests use it from the isolate's thread only.
unsafe impl Sync for Host {}

impl Pool for Host {
    fn threads(&self) -> usize {
        1
    }

    fn run(&self, tasks: Vec<Task<'_>>) {
        self.inner.run(tasks);
    }
}

impl Platform for Host {
    fn now(&self) -> Duration {
        self.inner.now()
    }

    fn wall_clock(&self) -> Duration {
        self.inner.wall_clock()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn load_module(&self, a: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        let text = match specifier {
            "sees" => "export const list = []; export const global = globalThis;",
            "waits" => "import { list, global } from 'sees'; await 0; export { list, global }; export const later = [];",
            "names" => "const x = 1, y = 2; export { x as '\u{10F800}', y as '\u{10FBFF}' };",
            "makes" => "export const calls = () => { const own = {}; own.missing() }; export const spreads = () => { const own = {}; for (const x of own); }; export const maps = (f) => [1].map(f);",
            "imports" => "import * as waits from 'waits'; export const after = []; export { waits };",
            _ => return Err(a.module_not_found(referrer, specifier)),
        };
        Ok((specifier.into(), text.into()))
    }

    fn unhandled_rejection<'scope>(&self, a: &mut Scope<'scope, '_>, _: j8framework::JsObject<'scope>, reason: Value<'scope>) {
        let text = a.to_string(reason).map_or_else(|_| "?".into(), |s| String::from(&**s));
        self.rejected.borrow_mut().push((a.realm(), text));
    }
}

#[test]
fn an_unhandled_rejection_is_reported_in_the_rejecting_realm() {
    let host = Host::default();
    run(&host, false, &["var r = createRealm(); Promise.reject('outer'); r.eval(\"Promise.reject('inner')\"); 0"]);
    assert_eq!(*host.rejected.borrow(), [(0, "outer".into()), (1, "inner".into())]);
}

/// Each realm has a module map; what waits for a module goes on in the module's realm.
#[test]
fn modules_are_of_the_realm_that_imports_them() {
    for jit in [false, true] {
        let import = "import('imports').then(ns => { seen.push(ns.waits, ns.after) }); 0";
        let got = run(
            &Host::default(),
            jit,
            &[
                &format!("var seen = []; var r = createRealm(); r.seen = seen; r.eval(\"{import}\"); {import}"),
                "seen.map(x => Array.isArray(x) ? [x instanceof Array, x instanceof r.Array] : [x.global === globalThis, x.global === r, x.list instanceof r.Array, x.later instanceof r.Array]).join(';')",
            ],
        );
        assert_eq!(got, "false,true,true,true;false,true;true,false,false,false;true,false", "jit {jit}");
    }
}

/// A function of a module shows its source and is named in messages in every realm: its module is looked up in the realm it is of.
#[test]
fn the_functions_of_a_module_are_shown_in_other_realms() {
    for jit in [false, true] {
        let got = run(
            &Host::default(),
            jit,
            &[
                "var r = createRealm(), made; import('makes').then(ns => { made = ns }); 0",
                "r.made = made; r.eval(\"const say = (f) => { try { f() } catch (e) { return e.message } }; [String(made.calls), say(made.calls), String(made.spreads), say(made.spreads), say(() => made.maps(1)) ].join('|')\")",
            ],
        );
        let want = "() => { const own = {}; own.missing() }|own.missing is not a function|() => { const own = {}; for (const x of own); }|own is not iterable|number 1 is not a function";
        assert_eq!(got, want, "jit {jit}");
    }
}

/// The private-use characters that stand for lone surrogates inside the engine are names of their own, of a namespace and through a `ShadowRealm`.
#[test]
fn an_export_is_not_found_by_the_surrogate_its_name_could_stand_for() {
    for jit in [false, true] {
        let got = run(
            &Host::default(),
            jit,
            &[
                "var seen = {}, s = new ShadowRealm(); import('names').then(ns => { seen.namespace = [ns['\\u{10F800}'], ns['\\u{10FBFF}'], ns['\\ud800'], '\\udbff' in ns] }); \
                 ['\\u{10F800}', '\\u{10FBFF}', '\\ud800', '\\udbff'].forEach((n, i) => s.importValue('names', n).then(v => { seen[i] = v }, e => { seen[i] = e.name })); 0",
                "[seen.namespace.map(String), seen[0], seen[1], seen[2], seen[3]].join()",
            ],
        );
        assert_eq!(got, "1,2,undefined,false,1,2,TypeError,TypeError", "jit {jit}");
    }
}

/// What an embedder keeps by realm: the word it gives each points at one.
struct Page {
    name: &'static str,
    log: Rc<RefCell<Vec<&'static str>>>,
}

fn note(word: u64) {
    // SAFETY: the word of every realm in these tests is the address of a page that outlives the isolate
    let page = unsafe { &*core::ptr::with_exposed_provenance::<Page>(usize::try_from(word).expect("an address")) };
    page.log.borrow_mut().push(page.name);
}

#[test]
fn an_embedder_hears_of_every_change_of_the_running_realm() {
    let log = Rc::<RefCell<Vec<&'static str>>>::default();
    let pages = ["outer", "inner"].map(|name| Page { name, log: Rc::clone(&log) });
    let word = |i: usize| core::ptr::from_ref(&pages[i]).expose_provenance() as u64;
    let platform = DefaultPlatform::default();
    let mut js = Js::new(&platform, executor(false), CreateParams::default());
    js.enter(|a| {
        assert_eq!((a.realm(), a.realm_host()), (0, 0));
        a.set_realm_host(word(0));
        let other = a.create_realm(&Builtins);
        a.enter_realm(other, |a| {
            assert_eq!((a.realm(), a.realm_host()), (1, 0));
            a.set_realm_host(word(1));
            install(a)
        })?;
        assert_eq!(a.realm_host(), word(0));
        assert_eq!(a.in_realm(1, |a| a.realm_host()), word(1));
        assert_eq!([j8framework::NO_REALM, 2].map(|none| a.in_realm(none, |a| a.realm())), [0, 0], "no such realm: the running one");
        a.set_realm_hook(Some(note));
        a.set_named(a.context.global.into(), "r", other.global.into())
    })
    .expect("set up");
    assert_eq!(js.eval("var f = r.eval('(function (cb) { return cb() })'); [f(() => r.here()), here()].join()"), "1,0");
    // `r.eval` and the script it runs; `f`, the callback, `r.here`, and back through each
    assert_eq!(*log.borrow(), ["inner", "outer", "inner", "outer", "inner", "outer", "inner", "outer"]);
}

/// Compiles nothing and counts what it is offered: functions entered, loops, callbacks of natives.
#[derive(Clone, Default)]
struct Counting(Arc<AtomicUsize>);

impl Counting {
    fn offered(&self) -> j8executor::Tiered {
        self.0.fetch_add(1, Ordering::Relaxed);
        j8executor::Tiered::Interpret
    }

    /// How much running a hot script in `cx` offers it.
    fn offered_by<'p>(&self, js: &mut Js<'p>, cx: &ScopeGlobal<'p, ContextBrand>) -> usize {
        let hot = "(function () { function f(x) { return x + 1 } let s = 0; for (let i = 0; i < 10; i++) s = f(s); return [s, 2].sort((a, b) => a - b).join() })()";
        let before = self.0.load(Ordering::Relaxed);
        let ran = js.isolate.enter(cx, &js.executor, |a| a.eval_code(hot, j8framework::CodeKind::Script).and_then(|v| a.to_string(v)).is_ok_and(|s| &**s == "2,10"));
        assert!(ran);
        self.0.load(Ordering::Relaxed) - before
    }
}

impl j8executor::Tier for Counting {
    fn threshold(&self) -> u32 {
        0
    }

    fn enter(&self, _: &mut j8executor::Entry<'_, '_, '_, '_, '_>) -> j8executor::Tiered {
        self.offered()
    }

    fn osr(&self, _: &mut j8executor::Entry<'_, '_, '_, '_, '_>, _: usize) -> j8executor::Tiered {
        self.offered()
    }

    fn callback<'scope>(&self, _: &Executor<'_>, _: &mut Scope<'scope, '_>, _: Value<'scope>, _: Value<'scope>) -> Option<j8framework::Callback<'scope>> {
        self.offered();
        None
    }
}

/// Machine code is of one realm, and all of it is entered through the tier.
#[test]
fn no_machine_code_is_entered_once_a_second_realm_of_an_agent_has_code() {
    let platform = DefaultPlatform::default();
    let tier = Counting::default();
    let mut js = Js::new(&platform, Executor::default().with_tier(tier.clone()), CreateParams::default());
    let first = js.isolate.enter(&js.cx, &js.executor, |a| a.mc.stash::<ContextBrand>(a.context));
    let second = js.isolate.create_context(&Builtins);
    let compiled = tier.offered_by(&mut js, &first);
    assert!(compiled > 20, "{compiled}");
    assert_eq!(tier.offered_by(&mut js, &second), compiled, "a context of an agent of its own");
    js.eval("var r = createRealm(); 0");
    assert_eq!(tier.offered_by(&mut js, &first), compiled, "no code in it yet");
    js.eval("r.eval('0')");
    assert_eq!([&first, &second].map(|cx| tier.offered_by(&mut js, cx)), [0, 0]);
}

/// `forgetRealm(f)`: the isolate stops holding the realm of `f`.
fn forget_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let realm = a.function_realm(args[0].as_object().expect("a function"))?;
    a.forget_realm(realm);
    Ok(Value::Undefined)
}

/// `collections()`: how many collections the heap has run.
#[expect(clippy::unnecessary_wraps, reason = "the signature of a native function")]
fn collections<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(Value::Number(f64::from(u32::try_from(a.mc.generation()).unwrap_or(u32::MAX))))
}

/// With `forgetRealm` and `collections`, collecting on its own each `threshold` bytes.
fn forgetful(platform: &dyn Platform, jit: bool, threshold: Option<usize>) -> Js<'_> {
    let mut js = Js::new(platform, executor(jit), CreateParams { collect_threshold: threshold.and_then(core::num::NonZeroUsize::new), ..CreateParams::default() });
    js.enter(|a| {
        for (name, f) in [("forgetRealm", forget_realm as NativeFn), ("collections", collections)] {
            let native = a.context.native(a.mc, f);
            a.set_named(a.context.global.into(), name, native.into())?;
        }
        Ok::<_, Error>(())
    })
    .expect("installed");
    js
}

impl Js<'_> {
    fn lives(&mut self, realm: u32) -> bool {
        self.enter(|a| a.realm_context(realm).is_some())
    }
}

#[test]
fn a_forgotten_realm_lives_while_it_is_reachable_and_is_collected_after() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, None);
        js.eval("var r = createRealm(); var f = r.eval('(function () { return [here(), []] })'); 0");
        js.isolate.collect();
        js.eval("forgetRealm(f)");
        js.isolate.collect();
        assert_eq!(js.eval("var [n, arr] = f(); [n, arr instanceof r.Array, arr instanceof Array, r.eval('[]') instanceof r.Array].join()"), "1,true,false,true", "jit {jit}");
        js.eval("r = f = arr = undefined");
        js.isolate.collect();
        assert!(!js.lives(1), "jit {jit}");
        js.enter(|a| assert_eq!(a.in_realm(1, |a| a.realm()), 0));
        assert_eq!(js.eval("createRealm().here()"), "2", "a number is not used again");
    }
}

#[test]
fn a_realm_nobody_forgot_is_kept() {
    let platform = DefaultPlatform::default();
    let mut js = forgetful(&platform, false, None);
    js.eval("createRealm(); 0");
    js.isolate.collect();
    assert!(js.lives(1));
}

/// A function made by code of a realm keeps it, whatever else of it is gone; a native runs in its caller's when its own is.
#[test]
fn code_keeps_its_realm_and_a_native_does_not() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, None);
        js.eval(
            "var f = createRealm().eval('(function () { return [here(), [] instanceof Array, typeof globalThis.createRealm].join() })'); forgetRealm(f); var n = createRealm().here; forgetRealm(n); 0",
        );
        js.isolate.collect();
        js.isolate.collect();
        assert_eq!((js.lives(1), js.lives(2)), (true, false), "jit {jit}");
        assert_eq!(js.eval("[f(), n()].join()"), "1,true,function,0", "jit {jit}");
    }
}

#[test]
fn a_realm_forgotten_while_its_code_runs_stays_until_it_returns() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, Some(256 << 10));
        let before = js.isolate.gc_cycles();
        let text = "function churn() { let keep = null; for (let i = 0; i < 50000; i++) keep = { a: [i], s: 'x' + i }; return keep.a[0] }
            createRealm().eval(`(function (forget, churn) {
                forget(here);
                const inner = churn();
                let mine = null;
                for (let i = 0; i < 50000; i++) mine = [i];
                return [here(), inner, mine instanceof Array].join();
            })`)(forgetRealm, churn)";
        assert_eq!(js.eval(text), "1,49999,true", "jit {jit}");
        assert!(js.isolate.gc_cycles() - before >= 3, "jit {jit}: collected while the realm's code was on the stack");
        js.isolate.collect();
        assert!(!js.lives(1), "jit {jit}");
    }
}

/// Machine code that runs when a second realm gets code goes on, and what it calls there stops for a collection: its frames are handed over with their realm.
#[test]
fn machine_code_hands_over_a_call_of_another_realm() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, Some(256 << 10));
        js.eval("function go(make) { let f = () => 0, got; for (let i = 0; i < 3; i++) { if (i === 2) f = make(); got = f(collections); } return [here(), [] instanceof Array, got] }");
        js.eval("for (let i = 0; i < 200; i++) go(() => () => 0)");
        js.eval("var r = createRealm(); 0");
        js.isolate.collect();
        let text = "var [n, mine, got] = go(() => r.eval(`(function (collections) {
                const before = collections();
                let k;
                for (let i = 0; i < 50000; i++) k = [i];
                return { n: here(), collected: collections() > before, k };
            })`)); [n, mine, got.n, got.collected, got.k instanceof r.Array, here()].join()";
        assert_eq!(js.eval(text), "0,true,1,true,true,0", "jit {jit}");
    }
}

/// A native on the stack is of a realm too: `next` of a forgotten one makes its result there after the generator, of this realm, ran and collected.
#[test]
fn a_realm_left_for_a_callback_is_there_to_come_back_to() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, Some(64 << 10));
        js.eval("var r = createRealm(); var code = r.eval('(function* () {})'), next = code.prototype.next, theirs = r.Object; forgetRealm(next)");
        js.eval("var g = (function* () { code = r = undefined; const before = collections(); let k; while (collections() < before + 3) k = [k && 1]; return 7 })()");
        assert_eq!(js.eval("var out = next.call(g); [out.value, out instanceof theirs, out instanceof Object].join()"), "7,true,false", "jit {jit}");
        js.isolate.collect();
        assert!(!js.lives(1), "jit {jit}");
    }
}

#[test]
fn forgotten_realms_do_not_pile_up() {
    let platform = DefaultPlatform::default();
    let mut js = forgetful(&platform, false, None);
    let sizes: Vec<usize> = (0..4)
        .map(|_| {
            js.eval("for (let i = 0; i < 40; i++) { const w = createRealm(); w.eval('var big = new Array(10000).fill(0).map((_, i) => ({ i }))'); forgetRealm(w.here) }");
            // the first clears what holds the contexts weakly
            js.isolate.collect();
            js.isolate.collect();
            js.isolate.heap_used()
        })
        .collect();
    assert!(sizes[1..].iter().all(|&s| s < sizes[0] * 2), "{sizes:?}");
    assert!((1..=160).all(|realm| !js.lives(realm)));
}

/// The realm's objects are old by then, and only a full collection frees those.
#[test]
fn the_first_collection_after_a_realm_is_forgotten_frees_it() {
    let platform = DefaultPlatform::default();
    let mut js = forgetful(&platform, false, Some(1 << 20));
    js.eval("var w = createRealm(); var fill = new w.Function('globalThis.keep = []; for (let i = 0; i < 20000; i++) keep.push({ i })'); fill()");
    js.isolate.collect();
    js.eval("forgetRealm(fill); w = fill = undefined");
    js.eval("const before = collections(); while (collections() === before) ({ at: before });");
    assert!(!js.lives(1));
}

/// `WeakRef` targets kept to the end of the job and what a `FinalizationRegistry` calls are the agent's (§9.9, §9.12), not a realm's.
#[test]
fn weak_references_and_finalization_are_the_agents() {
    for jit in [false, true] {
        let steps = [
            "var r = createRealm(); var seen = []; var fr = r.eval('(function (push) { return new FinalizationRegistry(h => push([h, here(), [] instanceof Array].join())) })')(x => seen.push(x)); \
             (function () { fr.register(new r.Object(), 'gone') })(); var wr = new r.WeakRef(new r.Object()); wr.deref() !== undefined",
            "0",
            "0",
            "[seen.join(';'), wr.deref() === undefined].join('|')",
        ];
        assert_eq!(run(&DefaultPlatform::default(), jit, &steps), "gone,1,true|true", "jit {jit}");
    }
}

/// Each `ShadowRealm` goes with the last thing that leads into it, and a wrapped function is such a thing: of a native too, which runs there and nowhere else.
#[test]
fn a_shadow_realm_lives_as_long_as_what_leads_into_it() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, None);
        js.eval("var s = new ShadowRealm(); s.evaluate('globalThis.secret = 1'); var ev = s.evaluate('eval'), other = new ShadowRealm(); other.evaluate('0'); s = undefined; 0");
        js.isolate.collect();
        js.isolate.collect();
        assert_eq!((js.lives(1), js.lives(2)), (true, true), "jit {jit}");
        assert_eq!(js.eval("[ev('typeof secret'), typeof secret, other.evaluate('typeof secret')].join()"), "number,undefined,undefined", "jit {jit}");
        js.eval("other = undefined");
        js.isolate.collect();
        assert_eq!((js.lives(1), js.lives(2)), (true, false), "jit {jit}");
        js.eval("ev = undefined");
        js.isolate.collect();
        assert!(!js.lives(1), "jit {jit}");
    }
}

/// Realms made and dropped are collected on the heap's own schedule, and so is garbage of code that runs inside one.
#[test]
fn shadow_realms_do_not_pile_up() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut js = forgetful(&platform, jit, Some(4 << 20));
        js.eval("function make(n) { let sum = 0; for (let i = 0; i < n; i++) sum += new ShadowRealm().evaluate('[1, 2].length'); return sum }");
        assert_eq!(js.eval("make(20)"), "40", "jit {jit}");
        js.isolate.collect();
        let before = js.enter(|a| a.heap_used());
        assert_eq!(js.eval("make(200)"), "400", "jit {jit}");
        let live = (1..=220).filter(|&n| js.lives(n)).count();
        assert!(live < 100, "jit {jit}: {live} of 220 realms are alive with no collection asked for");
        js.isolate.collect();
        let after = js.enter(|a| a.heap_used());
        assert!(after < before + (256 << 10), "jit {jit}: {before} -> {after}");
        let cycles = js.isolate.gc_cycles();
        assert_eq!(js.eval("var s = new ShadowRealm(); s.evaluate('let k; for (let i = 0; i < 300000; i++) k = [i]; k[0]')"), "299999", "jit {jit}");
        assert!(js.isolate.gc_cycles() > cycles, "jit {jit}: collected while the code ran");
    }
}
