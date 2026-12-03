use j8executor::Executor;
use j8platform::DefaultPlatform;

struct Calc;

#[j8::module("demo:calc", "calc")]
impl Calc {
    fn add(a: f64, b: f64) -> f64 {
        a + b
    }
}

struct Greeter;

#[j8::object("greeter")]
impl Greeter {
    fn hello(name: &str) -> String {
        format!("hello {name}")
    }
}

j8::runtime! {
    Base {
        globals: [Greeter],
        modules: [Calc],
        prelude: "globalThis.layers = ['base'];",
    }
}

j8::runtime! {
    Child: Base {
        natives: [Greeter],
        prelude: "layers.push('child');",
    }
}

#[test]
fn runtime_layers_modules_and_preludes() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("preludes run");
        rt.eval_module("import calc, { add } from 'calc'; import again from 'demo:calc'; globalThis.sum = add(1, 2) + calc.add(3, 4) + (again === calc ? 100 : 0);", "main.mjs").expect("module runs");
        let r = rt.eval("[sum, layers.join(), greeter.hello('j8'), typeof __j8_native.greeter.hello, Object.keys(globalThis).includes('__j8_native')].join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "110|base,child|hello j8|function|false");
    });
}

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl, reason = "an async binding that is ready at once is part of what is tested")]
    async fn echo(x: f64) -> f64 {
        x
    }

    async fn double(p: j8::Promise<f64>) -> Result<f64, j8::frame::Error> {
        Ok(p.await? * 2.0)
    }
}

j8::runtime! {
    Async {
        globals: [Later],
    }
}

#[test]
fn runtimes_sharing_a_platform_settle_their_own_work() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let one = Async::runtime(set, Executor::default()).expect("runtime");
        let two = Async::runtime(set, Executor::default()).expect("runtime");
        one.eval("later.echo(1).then(v => globalThis.got = v)", "one.js").expect("script runs");
        two.eval("later.echo(2).then(v => globalThis.got = v)", "two.js").expect("script runs");
        one.run_until_idle().expect("loop runs");
        two.run_until_idle().expect("loop runs");
        let (a, b) = (one.eval("got", "a.js").expect("got"), two.eval("got", "b.js").expect("got"));
        assert_eq!((one.text(&a), two.text(&b)), ("1".to_owned(), "2".to_owned()));
    });
}

#[test]
fn promise_handles_await_js_promises() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const out = [];
            let resolveLate;
            const late = new Promise(r => resolveLate = r);
            later.double(Promise.resolve(21)).then(v => out.push('resolved ' + v));
            later.double(5).then(v => out.push('plain ' + v));
            later.double(Promise.reject(new Error('no'))).catch(e => out.push('rejected ' + e.message));
            later.double(late).then(v => out.push('late ' + v));
            later.echo(0).then(() => resolveLate(4));
            later.double({ then(f) { f(8); } }).then(v => out.push('thenable ' + v));
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out.sort().join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "late 8|plain 10|rejected no|resolved 42|thenable 16");
    });
}

#[test]
fn rejections_keep_their_own_reasons() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const out = [];
            let rejectA, rejectB;
            const a = new Promise((_, r) => rejectA = r);
            const b = new Promise((_, r) => rejectB = r);
            later.double(a).catch(e => out.push('a:' + e));
            later.double(b).catch(e => out.push('b:' + e));
            later.echo(0).then(() => { rejectB('second'); rejectA('first'); });
            let after = 'unset';
            later.echo(0).then(() => { try { after = 'clean'; } catch (e) { after = 'stale ' + e; } });
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out.sort().join('|') + '|' + after", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "a:first|b:second|clean");
    });
}

struct Refusing(DefaultPlatform);

impl j8::frame::Pool for Refusing {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for Refusing {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./refused.mjs" => Err(scope.throw(j8::frame::ErrorKind::Range, &format!("{referrer} may not import {specifier}"))),
            "./ok.mjs" => Ok((String::from("ok.mjs"), String::from("export const ok = 1;"))),
            "./side.mjs" => Ok((String::from("side.mjs"), String::from("globalThis.sideRuns = (globalThis.sideRuns || 0) + 1; export const s = 1;"))),
            "./async_tla.mjs" => Ok((String::from("async_tla.mjs"), String::from("await Promise.resolve(1); export const t = 2;"))),
            "./bad_syntax.mjs" => Ok((String::from("bad_syntax.mjs"), String::from("export const = ;"))),
            "./cyc_a.mjs" => Ok((String::from("cyc_a.mjs"), String::from("import { b } from './cyc_b.mjs'; export const a = 10; export function getB() { return b; }"))),
            "./cyc_b.mjs" => Ok((String::from("cyc_b.mjs"), String::from("import { a } from './cyc_a.mjs'; export const b = 20; export function getA() { return a; }"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn a_failed_module_load_throws_the_hosts_error() {
    let platform = Base::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        assert!(rt.eval_module("import './refused.mjs';", "main.mjs").is_err(), "a refused static import fails the module");
        assert!(rt.exception_text().starts_with("RangeError: main.mjs may not import ./refused.mjs"), "{}", rt.exception_text());
        rt.eval("globalThis.seen = []; for (const s of ['./refused.mjs', './missing.mjs', './ok.mjs']) import(s).then((m) => seen.push(m.ok), (e) => seen.push(`${e.name}: ${e.message}`));", "dynamic.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("seen.join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "RangeError: dynamic.js may not import ./refused.mjs|TypeError: Cannot find module './missing.mjs' imported from 'dynamic.js'|1");
    });
}

#[test]
fn async_suspend_preserves_high_water_registers() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            function f(a, b, c, d, e, g) { return a + b + c + d + e + g; }
            let out;
            (async function () {
                const kept = f(1, 2, 3, 4, 5, 6);
                const extra = ((10 + 20) + (30 + 40)) + ((1 + 2) + (3 + 4));
                const awaited = await later.echo(kept + extra);
                const callRes = f(1, 2, 3, 4, 5, await later.echo(6));
                out = kept + ':' + awaited + ':' + callRes;
            })();
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "21:131:21");
    });
}

#[test]
fn require_module_evaluates_sync_and_rejects_tla() {
    let platform = Base::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let sync_src = "import { ok } from './ok.mjs'; globalThis.hits = (globalThis.hits || 0) + 1; export const val = ok + 41; export default 'hi';";
        rt.enter(|a| {
            let ns = a.require_module("sync.mjs", sync_src).expect("sync module");
            let val = a.get_named(ns.into(), "val").expect("val");
            let def = a.get_named(ns.into(), "default").expect("default");
            assert_eq!(val.as_number(), Some(42.0));
            assert_eq!(&**a.to_string(def).expect("str"), "hi");

            let ns2 = a.require_module("sync.mjs", sync_src).expect("cached module");
            assert!(j8::frame::ScopeLocal::ptr_eq(ns, ns2));

            // Transitive TLA rejects before running any sync sibling in the graph.
            let err = a
                .require_module("tla_entry.mjs", "import './side.mjs'; import './async_tla.mjs'; export const x = 1;")
                .expect_err("transitive TLA fails sync require");
            assert!(matches!(err, j8::frame::Error::Exception));
            let ex = a.take_exception();
            let text = String::from(&**a.to_string(ex).expect("ToString"));
            assert!(text.starts_with("TypeError:"), "{text}");

            // Cyclic synchronous ESM graphs link and evaluate cleanly.
            let cyc = a.require_module("cyc_entry.mjs", "import { getB } from './cyc_a.mjs'; export const sum = getB() + 1;").expect("cyclic sync");
            assert_eq!(a.get_named(cyc.into(), "sum").expect("sum").as_number(), Some(21.0));

            // Throwing module caches its failure and reports consistently on retry.
            for _ in 0..2 {
                let err = a.require_module("boom.mjs", "throw new RangeError('boom');").expect_err("throwing module");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = a.take_exception();
                assert_eq!(&**a.to_string(ex).expect("ToString"), "RangeError: boom");
            }

            // Missing dependency and syntax-broken dependency roll back cleanly across retries.
            for _ in 0..2 {
                let err = a.require_module("missing_dep.mjs", "import { x } from './nope.mjs'; export { x };").expect_err("missing dep");
                assert!(matches!(err, j8::frame::Error::Exception));
                let _ = a.take_exception();

                let err = a.require_module("syntax_dep.mjs", "import { x } from './bad_syntax.mjs'; export { x };").expect_err("syntax dep");
                assert!(matches!(err, j8::frame::Error::Exception));
                let _ = a.take_exception();
            }
        });
        rt.run_until_idle().expect("loop runs cleanly");
        let check = rt.eval("(globalThis.hits) + ':' + (globalThis.sideRuns || 0)", "hits.js").expect("hits");
        assert_eq!(rt.text(&check), "1:0");

        // A TLA module already evaluated via import() must still be rejected by require_module.
        rt.eval_module("import { t } from './async_tla.mjs'; globalThis.importedT = t;", "import_tla.mjs").expect("import tla");
        rt.run_until_idle().expect("tla finishes");
        let t_val = rt.eval("globalThis.importedT", "t.js").expect("t");
        assert_eq!(rt.text(&t_val), "2");
        rt.enter(|a| {
            let err = a.require_module("async_tla.mjs", "await Promise.resolve(1); export const t = 2;").expect_err("settled TLA still rejected");
            assert!(matches!(err, j8::frame::Error::Exception));
            let ex = a.take_exception();
            assert!(String::from(&**a.to_string(ex).expect("str")).starts_with("TypeError:"));
        });
    });
}

struct Reenter;

#[j8::object("reenter")]
impl Reenter {
    fn sync_require(a: &mut j8::frame::Scope<'_, '_>, path: String, text: String) -> Result<bool, j8::frame::Error> {
        a.require_module(&path, &text)?;
        Ok(true)
    }
}

j8::runtime! {
    SyncHost: Base {
        globals: [Reenter],
    }
}

#[test]
fn require_module_rejects_reentrant_evaluating_module() {
    let platform = SyncHost::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = SyncHost::runtime(set, Executor::default()).expect("runtime");
        let src = "
            let caught = '';
            try {
                reenter.syncRequire('self.mjs', '');
            } catch (e) {
                caught = e.name + ':' + e.message;
            }
            globalThis.reenterCaught = caught;
            export const ok = 1;
        ";
        rt.enter(|a| {
            let ns = a.require_module("self.mjs", src).expect("outer require finishes cleanly");
            assert_eq!(a.get_named(ns.into(), "ok").expect("ok").as_number(), Some(1.0));
        });
        let got = rt.eval("globalThis.reenterCaught", "check.js").expect("check");
        assert!(rt.text(&got).starts_with("TypeError:"), "{}", rt.text(&got));
    });
}

struct ReentrantResolver(DefaultPlatform);

impl j8::frame::Pool for ReentrantResolver {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for ReentrantResolver {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./reenter_same.mjs" => {
                // Attempt to re-enter the outer module currently in-flight (`outer_same.mjs`)
                let err = scope.require_module("outer_same.mjs", "import { x } from './reenter_same.mjs'; export { x };").expect_err("same-path re-entry during resolve must fail");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = scope.take_exception();
                assert!(String::from(&**scope.to_string(ex).expect("str")).starts_with("TypeError:"));
                Ok((String::from("reenter_same.mjs"), String::from("export const x = 7;")))
            }
            "./reenter_other_and_fail.mjs" => {
                // Attempt an independent require_module inside resolver, then fail the outer load
                let err = scope.require_module("other.mjs", "export const v = 99;").expect_err("nested require during resolve must fail");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = scope.take_exception();
                assert!(String::from(&**scope.to_string(ex).expect("str")).starts_with("TypeError:"));
                Err(scope.module_not_found(referrer, specifier))
            }
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn require_module_rejects_reentrant_resolver_callback() {
    let platform = Base::platform(ReentrantResolver(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.enter(|a| {
            // Even when the resolver catches the re-entry TypeError and completes, outer loads cleanly.
            let ns = a.require_module("outer_same.mjs", "import { x } from './reenter_same.mjs'; export { x };").expect("outer completes");
            assert_eq!(a.get_named(ns.into(), "x").expect("x").as_number(), Some(7.0));

            // Failing outer load does not leave partial records or block subsequent loading of other.mjs.
            let err = a.require_module("outer_fail.mjs", "import './reenter_other_and_fail.mjs';").expect_err("outer fails");
            assert!(matches!(err, j8::frame::Error::Exception));
            let _ = a.take_exception();

            let other = a.require_module("other.mjs", "export const v = 99;").expect("other loads after outer failure");
            assert_eq!(a.get_named(other.into(), "v").expect("v").as_number(), Some(99.0));
        });
    });
}

struct DepPlatform(DefaultPlatform);

impl j8::frame::Pool for DepPlatform {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for DepPlatform {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./dep.mjs" => Ok((String::from("dep.mjs"), String::from("export const x = 42;"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn module_body_loads_other_modules_and_reuses_import_meta_and_namespace() {
    let platform = SyncHost::platform(DepPlatform(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = SyncHost::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module(
            "
            import * as dep from './dep.mjs';
            const beforeMeta = import.meta.url;
            for (let i = 0; i < 8; i++) {
                reenter.syncRequire(`extra-${i}.mjs`, `export const v = ${i};`);
            }
            globalThis.out = `${beforeMeta}|${import.meta.url}|${dep.x}`;
            ",
            "entry.mjs",
        )
        .expect("entry module runs");
        let got = rt.eval("globalThis.out", "check.js").expect("check");
        assert_eq!(rt.text(&got), "entry.mjs|entry.mjs|42");
    });
}
