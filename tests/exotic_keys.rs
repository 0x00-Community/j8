//! Objects that do not answer for a key with the properties they have: proxies, typed arrays and module namespaces. Each case is there with its opposite,
//! the key or the object right beside it that is an ordinary one.

use std::time::Duration;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, NativeFn, Platform, Pool, Scope, Source, Task, Value, ValueKind};
use j8platform::DefaultPlatform;

/// `callable(o)`: what the object says about being callable, once the byte of its class agrees with its state.
fn callable<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    let ValueKind::Object(o) = args[0].kind() else { panic!("an object") };
    assert_eq!(o.is_callable(), o.borrow().kind.is_callable());
    assert_eq!(a.is_callable(args[0]), o.is_callable());
    Ok(Value::Bool(o.is_callable()))
}

#[derive(Default)]
struct Modules(DefaultPlatform);

impl Pool for Modules {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<Task<'_>>) {
        self.0.run(jobs);
    }
}

impl Platform for Modules {
    fn now(&self) -> Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), Error> {
        match specifier {
            "./dep.mjs" => Ok((specifier.to_owned(), "export let x = 1; export function up() { x++ }".to_owned())),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

fn check(module: Option<&str>, cases: &[(&str, &str)]) {
    let platform = Modules::default();
    for jit in [false, true] {
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let cx = isolate.create_context(&Builtins);
        isolate
            .enter(&cx, &executor, |a| {
                let native = a.context.native(a.mc, callable as NativeFn);
                a.set_named(a.context.global.into(), "callable", native.into())
            })
            .expect("installed");
        if let Some(text) = module {
            executor.eval_module(&mut isolate, &cx, &Source { text, file: "main.mjs" }).expect("the module runs");
        }
        for &(case, want) in cases {
            let text = format!("(() => {{ try {{ return String({case}) }} catch (e) {{ return e.name }} }})()");
            let g = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "case.js" }).expect("it runs");
            let got = isolate.enter(&cx, &executor, |a| {
                let v = a.local(&g);
                String::from(&**a.to_string(v).expect("a string"))
            });
            assert_eq!(got, want, "jit {jit}: {case}");
        }
    }
}

/// Of the keys that look like numbers only those that a number is written as are numeric: the others are properties like any.
#[test]
fn a_typed_array_answers_for_canonical_numeric_strings_only() {
    // For each key: read, `in`, own, whether a write to it arrives, and whether it can be deleted then
    let probe = |key: &str| {
        format!(
            "((k) => {{ const t = new Uint8Array([7, 8]); t.__proto__ = {{ __proto__: Uint8Array.prototype, [k]: 'far' }}; \
             const before = [t[k], k in t, Object.hasOwn(t, k)]; t[k] = 5; return [...before, t[k], Object.hasOwn(t, k), Reflect.deleteProperty(t, k)].join() }})('{key}')"
        )
    };
    let element = "7,true,true,5,true,false";
    let none = ",false,false,,false,true";
    let ordinary = "far,true,false,5,true,true";
    let keys = [
        ("0", element),
        ("2", none),
        ("-0", none),
        ("-1", none),
        ("1.5", none),
        ("Infinity", none),
        ("-Infinity", none),
        ("NaN", none),
        ("1e+21", none),
        ("1e3", ordinary),
        ("01", ordinary),
        ("+1", ordinary),
        ("1.0", ordinary),
        ("-NaN", ordinary),
        ("", ordinary),
        ("own", ordinary),
    ];
    let texts: Vec<_> = keys.iter().map(|&(k, want)| (probe(k), want)).collect();
    check(None, &texts.iter().map(|(t, want)| (t.as_str(), *want)).collect::<Vec<_>>());
}

#[test]
fn a_typed_array_has_properties_and_a_prototype_as_well() {
    check(
        None,
        &[
            ("new Uint8Array(3).length", "3"),
            ("Object.hasOwn(new Uint8Array(3), 'length')", "false"),
            ("(t => { Object.defineProperty(t, 'length', { value: 9 }); return t.length })(new Uint8Array(3))", "9"),
            ("(t => { t.__proto__ = { get length() { return this === t } }; return t.length })(new Uint8Array(3))", "true"),
            ("(t => { t.__proto__ = null; return [t.length, t[0], 'length' in t].join() })(new Uint8Array([4]))", ",4,false"),
            ("(t => { const s = Symbol(); const no = s in t; t[s] = 1; return [no, s in t, t[s]].join() })(new Uint8Array(1))", "false,true,1"),
            ("(t => { t.__proto__ = new Proxy({}, { get: (_, k) => 'trap ' + k, has: () => true }); return [t.x, 'x' in t, t[0], t[5], 5 in t].join() })(new Uint8Array([4]))", "trap x,true,4,,false"),
            // Something that inherits from one: an element is found, a key past the end stops there
            ("(o => { o[0] = 6; o[9] = 6; return [o[0], Object.hasOwn(o, 0), Object.hasOwn(o, 9), o[9]].join() })(Object.create(new Uint8Array([4])))", "6,true,false,"),
            ("(t => { const o = Object.create(t); o[0] = 6; return t[0] })(new Uint8Array([4]))", "4"),
            ("Reflect.set(new Uint8Array([4]), 0, 6, 1)", "false"),
            // The buffer is gone
            ("(t => { t.own = 1; t.buffer.transfer(); return [t.length, t[0], 0 in t, t.own].join() })(new Uint8Array([4]))", "0,,false,1"),
            // The buffer cannot be written
            (
                "(t => [Reflect.set(t, 0, 6), t[0], Object.getOwnPropertyDescriptor(t, 0).writable, Reflect.set(t, 'own', 1), t.own].join())(new Uint8Array(new Uint8Array([4]).buffer.transferToImmutable()))",
                "false,4,false,true,1",
            ),
            ("(t => [Reflect.set(t, 0, 6), t[0], Object.getOwnPropertyDescriptor(t, 0).writable].join())(new Uint8Array([4]))", "true,6,true"),
            (
                "(t => [Reflect.defineProperty(t, 0, { value: 5 }), t[0], Reflect.defineProperty(t, 1, { value: 5 }), Reflect.defineProperty(t, 0, { get() {} })].join())(new Uint8Array([4]))",
                "true,5,false,false",
            ),
        ],
    );
}

#[test]
fn a_revoked_proxy_answers_for_nothing() {
    let operations =
        ["p.x", "p.x = 1", "'x' in p", "delete p.x", "Object.hasOwn(p, 'x')", "Object.defineProperty(p, 'x', { value: 1 })", "p[Symbol.iterator]", "Object.create(p).x", "Object.getPrototypeOf(p)"];
    for (revoke, throws) in [("", false), ("r.revoke();", true)] {
        let texts: Vec<_> =
            operations.iter().map(|op| format!("(() => {{ const r = Proxy.revocable({{}}, {{}}), p = r.proxy; {revoke} try {{ {op} }} catch (e) {{ return e.name }} return 'fine' }})()")).collect();
        check(None, &texts.iter().map(|t| (t.as_str(), if throws { "TypeError" } else { "fine" })).collect::<Vec<_>>());
    }
}

#[test]
fn a_namespace_answers_for_its_exports() {
    check(
        Some("import * as ns from './dep.mjs'; globalThis.ns = ns;"),
        &[
            ("[ns.x, ns.y].join()", "1,"),
            ("[(ns.up(), ns.x), 'x' in ns, 'y' in ns].join()", "2,true,false"),
            ("[Object.hasOwn(ns, 'x'), Object.hasOwn(ns, 'y')].join()", "true,false"),
            ("[Reflect.set(ns, 'x', 1), Reflect.set(ns, 'y', 1), Reflect.set(ns, Symbol.toStringTag, 1), Reflect.set(ns, Symbol(), 1)].join()", "false,false,false,false"),
            (
                "[Reflect.deleteProperty(ns, 'x'), Reflect.deleteProperty(ns, 'y'), Reflect.deleteProperty(ns, Symbol.toStringTag), Reflect.deleteProperty(ns, Symbol())].join()",
                "false,true,false,true",
            ),
            ("[ns[Symbol.toStringTag], Symbol.toStringTag in ns, ns[Symbol.iterator], Symbol.iterator in ns].join()", "Module,true,,false"),
            ("[Reflect.defineProperty(ns, 'x', { value: ns.x }), Reflect.defineProperty(ns, 'x', { value: 0 }), Reflect.defineProperty(ns, 'y', { value: 0 })].join()", "true,false,false"),
            // Through something that inherits from it, a symbol that it does not have cannot be written either
            ("(o => [o.x === ns.x, Reflect.set(o, 'y', 1), Reflect.set(o, Symbol.iterator, 1)].join())(Object.create(ns))", "true,false,false"),
        ],
    );
}

#[test]
fn a_callable_object_says_so_whatever_happened_to_it() {
    check(
        None,
        &[
            ("callable(() => 1)", "true"),
            ("callable(class {})", "true"),
            ("callable(Math.max)", "true"),
            ("callable((() => 1).bind())", "true"),
            ("(f => (new Promise(r => { f = r }), callable(f)))()", "true"),
            ("callable(Proxy.revocable({}, {}).revoke)", "true"),
            ("callable(new Proxy(() => 1, {}))", "true"),
            ("callable(new Proxy({}, {}))", "false"),
            ("(r => (r.revoke(), callable(r.proxy)))(Proxy.revocable(() => 1, {}))", "true"),
            ("(r => (r.revoke(), callable(r.proxy)))(Proxy.revocable({}, {}))", "false"),
            ("callable(callable)", "true"),
            ("[{}, [], /a/, new Error(), new Map(), new Uint8Array(1), Object('a'), Promise.resolve(), Object.create(Math.max)].some(callable)", "false"),
            // State of its own is made for it when it first gets a symbol or a private name
            ("[() => 1, function () {}, Math.min, (() => 1).bind()].every(f => { f[Symbol()] = 1; f.own = 1; delete f.own; return callable(f) })", "true"),
            ("[{}, [], /a/, new Error()].some(o => { o[Symbol()] = 1; return callable(o) })", "false"),
            ("(f => { class A extends function (x) { return x } { #p = 1 } new A(f); return callable(f) })(() => 1)", "true"),
        ],
    );
}

#[test]
fn instanceof_looks_through_a_bound_function() {
    check(
        None,
        &[
            ("(A => new A() instanceof A.bind())(class {})", "true"),
            ("(A => ({}) instanceof A.bind())(class {})", "false"),
            ("(A => new A() instanceof A.bind().bind())(class {})", "true"),
            ("(A => { A[Symbol()] = 1; return [new A() instanceof A, {} instanceof A].join() })(function () {})", "true,false"),
            ("[] instanceof Array", "true"),
            ("[] instanceof Map", "false"),
            ("[] instanceof (() => 1)", "TypeError"),
            ("[] instanceof {}", "TypeError"),
        ],
    );
}
