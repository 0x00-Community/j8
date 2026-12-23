use std::time::Duration;

use j8::frame::{JsObject, Platform, Pool, Scope, ScopeGlobal, Settled, Task, Value, ValueBrand};
use j8executor::Executor;
use j8lockfree::Chain;
use j8platform::DefaultPlatform;

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl, reason = "the binding settles on the event loop, after the module has suspended")]
    async fn echo(x: f64) -> f64 {
        x
    }
}

j8::runtime! {
    Waiting {
        globals: [Later],
    }
}

#[derive(Default)]
struct Sources(DefaultPlatform, Chain<String>);

impl Sources {
    const DEPENDENCY: &str = "globalThis.order = ['dependency starts']; export const value = await later.echo(20); order.push('dependency done');";
    const FAILING: &str = "await later.echo(0); throw new Error('dependency failed');";
}

impl Pool for Sources {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<Task<'_>>) {
        self.0.run(jobs);
    }
}

impl Platform for Sources {
    fn now(&self) -> Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./dependency.mjs" => Ok((specifier.to_owned(), Self::DEPENDENCY.to_owned())),
            "./failing.mjs" => Ok((specifier.to_owned(), Self::FAILING.to_owned())),
            "./exports.mjs" => Ok((
                specifier.to_owned(),
                format!("globalThis.runs = (globalThis.runs ?? 0) + 1; export const from = '{referrer}', add = (a, b) => a + b, list = [], runs = () => globalThis.runs; export default 7;"),
            )),
            "./counter.mjs" => Ok((specifier.to_owned(), String::from("export let c = 0; export function set(x) { c = x; } export function get() { return c; }"))),
            "./broken.mjs" => Ok((specifier.to_owned(), String::from("export const = 1;"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }

    fn unhandled_rejection<'scope>(&self, scope: &mut Scope<'scope, '_>, _: JsObject<'scope>, reason: Value<'scope>) {
        let reason = text(scope, reason);
        self.1.push(reason);
    }
}

fn state(rt: &j8::Runtime<'_>, evaluation: &ScopeGlobal<'_, ValueBrand>) -> String {
    rt.enter(|a| match Scope::promise_state(a.local(evaluation)) {
        None => String::from("not a promise"),
        Some(Settled::Pending) => String::from("pending"),
        Some(Settled::Fulfilled(v)) => format!("fulfilled {}", text(a, v)),
        Some(Settled::Rejected(v)) => format!("rejected {}", text(a, v)),
    })
}

fn text<'scope>(a: &mut Scope<'scope, '_>, v: j8::frame::Value<'scope>) -> String {
    a.to_string(v).map_or_else(|_| String::from("<ToString threw>"), |s| String::from(&**s))
}

#[test]
fn module_evaluation_waits_for_top_level_await() {
    let platform = Waiting::platform(Sources::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Waiting::runtime(set, Executor::default()).expect("runtime");
        let src = "import { value } from './dependency.mjs'; order.push('main starts'); globalThis.result = value + await later.echo(22); order.push('main done');";
        let evaluation = rt.eval_module(src, "main.mjs").expect("module starts");
        rt.run_until_idle().expect("loop runs");
        assert_eq!(state(&rt, &evaluation), "fulfilled undefined");
        let r = rt.eval("order.join('|') + '|' + result", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "dependency starts|dependency done|main starts|main done|42");
    });
}

#[test]
fn module_evaluation_rejects_when_a_dependency_throws_after_await() {
    let platform = Waiting::platform(Sources::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Waiting::runtime(set, Executor::default()).expect("runtime");
        let evaluation = rt.eval_module("import './failing.mjs'; globalThis.reached = true;", "main.mjs").expect("module starts");
        rt.run_until_idle().expect("loop runs");
        assert_eq!(state(&rt, &evaluation), "rejected Error: dependency failed");
        let r = rt.eval("typeof reached", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "undefined");
    });
}

#[test]
fn a_module_that_throws_is_reported_once_as_the_evaluation_error() {
    let platform = Waiting::platform(Sources::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Waiting::runtime(set, Executor::default()).expect("runtime");
        assert!(rt.eval_module("throw new Error('at the top');", "main.mjs").is_err(), "evaluation fails");
        assert!(rt.exception_text().starts_with("Error: at the top"), "{}", rt.exception_text());
        assert!(rt.eval_module("import './failing.mjs';", "sync-wait.mjs").is_ok(), "an awaiting module starts");
        rt.run_until_idle().expect("loop runs");
    });
    assert_eq!(platform.inner().1.iter().collect::<Vec<_>>(), ["Error: dependency failed"], "only the rejection after await reaches the platform, once");
}

#[test]
fn a_shadow_realm_imports_modules_of_its_own() {
    let platform = Waiting::platform(Sources::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Waiting::runtime(set, Executor::default()).expect("runtime");
        let src = "import { runs } from './exports.mjs'; const s = new ShadowRealm(), out = globalThis.out = [];
            const get = async (spec, name) => { try { const v = await s.importValue(spec, name); return typeof v === 'function' ? v(20, 22) : v } catch (e) { return Object.getPrototypeOf(e) === TypeError.prototype } };
            for (const [spec, name] of [['./exports.mjs', 'default'], ['./exports.mjs', 'from'], ['./exports.mjs', 'add'], ['./exports.mjs', 'runs'], ['./exports.mjs', 'list'], ['./exports.mjs', 'none'], ['./broken.mjs', 'x'], ['./failing.mjs', 'x'], ['./missing.mjs', 'x']]) out.push(await get(spec, name));
            out.push(runs(), await new ShadowRealm().importValue('./exports.mjs', 'default'));
            // A stack read in one realm names the module of the other
            out.push(s.evaluate('new Error().stack').includes('main.mjs'));";
        let evaluation = rt.eval_module(src, "main.mjs").expect("module starts");
        rt.run_until_idle().expect("loop runs");
        assert_eq!(state(&rt, &evaluation), "fulfilled undefined");
        let r = rt.eval("out.join()", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "7,main.mjs,42,1,true,true,true,true,true,1,7,true");
    });
    assert_eq!(platform.inner().1.iter().count(), 0, "every rejection is handled");
}

/// What a module binds is read where it is, by the module, by what it calls and by who imports it, before and after it waits.
#[test]
fn a_hot_module_sees_each_store_to_its_bindings() {
    let src = "import { c, set, get } from './counter.mjs'; let own = 0, bad = 0; const read = () => own, write = x => { own = x; };
        const spin = () => { for (let i = 1; i < 3000; i++) { own = i; if (read() !== i) bad++; write(-i); if (own !== -i) bad++; set(i); if (c !== i || get() !== i) bad++; } };
        for (let i = 1; i < 3000; i++) { own = i; if (read() !== i) bad++; write(-i); if (own !== -i) bad++; set(i); if (c !== i || get() !== i) bad++; }
        spin(); own = 5; await later.echo(1); if (read() !== 5) bad++; spin(); globalThis.result = [bad, own, c].join();";
    let platform = Waiting::platform(Sources::default());
    for threshold in [None, Some(0), Some(64)] {
        j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
            let executor = threshold.map_or_else(Executor::default, |n| Executor::default().with_tier(j8jit::Jit::from(n)));
            let rt = Waiting::runtime(set, executor).expect("runtime");
            let evaluation = rt.eval_module(src, "main.mjs").expect("module starts");
            rt.run_until_idle().expect("loop runs");
            assert_eq!(state(&rt, &evaluation), "fulfilled undefined");
            let r = rt.eval("result", "check.js").expect("script runs");
            assert_eq!(rt.text(&r), "0,-2999,2999", "threshold {threshold:?}");
        });
    }
}
