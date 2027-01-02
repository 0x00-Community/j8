//! `Scope::set_async_context`: a value that follows the code across waits, as `AsyncLocalStorage` needs it.

use std::num::NonZeroUsize;
use std::time::Duration;

use j8::Host;
use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{CreateParams, Error, Scope, ScriptKind, Source, Value};
use j8platform::DefaultPlatform;

struct Context;

#[j8::object("context")]
impl Context {
    fn get<'scope>(a: &mut Scope<'scope, '_>) -> Value<'scope> {
        a.async_context()
    }

    fn set<'scope>(a: &mut Scope<'scope, '_>, v: Value<'scope>) {
        a.set_async_context(v);
    }

    fn wait<'scope>(a: &mut Scope<'scope, '_>, ms: f64) -> Result<Value<'scope>, Error> {
        a.after(Duration::from_secs_f64(ms / 1000.0), true).map(|(promise, _)| promise.into())
    }

    fn drain(a: &mut Scope<'_, '_>) -> Result<(), Error> {
        a.run_jobs()
    }
}

j8::runtime! {
    ContextHost {
        globals: [Context],
    }
}

const PRELUDE: &str = r"
globalThis.log = [];
// Contexts are objects, so that one that was moved and not followed shows
const run = (name, f) => { const old = context.get(); context.set({ name }); try { return f(); } finally { context.set(old); } };
const now = () => { const c = context.get(); return c === undefined ? '-' : c.name; };
const churn = () => { const a = []; for (let i = 0; i < 300; i++) a.push({ i, s: 'x' + i }); return a.length; };
const say = (what) => { churn(); log.push(what + ':' + now()); };
";

const CASES: &[(&str, &str, &str)] = &[
    (
        "await",
        r"const f = async (n) => { say(n + '1'); await null; say(n + '2'); await context.wait(1); say(n + '3'); try { await Promise.reject(1); } catch { say(n + '4'); } };
          run('a', () => f('a')); run('b', () => f('b')); f('n'); say('end');",
        "a1:a,a2:a,a3:a,a4:a,b1:b,b2:b,b3:b,b4:b,end:-,n1:-,n2:-,n3:-,n4:-",
    ),
    (
        "then",
        r"let go; const p = new Promise((r) => { go = r; });
          run('a', () => p.then(() => say('1')).then(() => say('2')).finally(() => say('3')));
          run('b', () => p.then(() => { say('4'); context.set({ name: 'lost' }); }));
          p.then(() => say('5')); run('c', () => go());
          Promise.resolve().then(() => run('d', () => Promise.reject(0))).catch(() => say('6'));",
        "1:a,2:a,3:a,4:b,5:-,6:-",
    ),
    (
        "thenables",
        r"run('a', () => Promise.resolve({ then(done) { say('1'); done(); } }).then(() => say('2')));
          run('b', () => (async () => { await { then(done) { say('3'); done(); } }; say('4'); })());",
        "1:a,2:a,3:b,4:b",
    ),
    (
        "generators",
        r"async function* g() { say('1'); yield 1; await null; say('2'); yield 2; }
          run('a', () => (async () => { for await (const x of g()) say('x' + x); })());
          run('b', async () => { const all = await Promise.all([1, 2].map(async (x) => { await null; say('m' + x); })); say('all' + all.length); });",
        "1:a,2:a,all2:b,m1:b,m2:b,x1:a,x2:a",
    ),
    ("leaks", r"context.set({ name: 'left' }); say('1'); Promise.resolve().then(() => say('2')); context.wait(1).then(() => say('3'));", "1:left,2:left,3:left"),
    ("nested", r"run('a', () => { Promise.resolve().then(() => say('1')); context.drain(); say('2'); }); say('3');", "1:a,2:a,3:-"),
];

#[test]
fn a_context_follows_the_code_that_waits() {
    for jit in [false, true] {
        for (name, body, expected) in CASES {
            let platform = DefaultPlatform::default();
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
                let lp = set.spawn_with_params(executor, &Builtins, CreateParams { collect_threshold: NonZeroUsize::new(256 << 10), ..CreateParams::default() });
                lp.enter(ContextHost::install);
                let run = |text: &str| {
                    let v = lp.eval(&Source { text, file: "context.js" }, ScriptKind::Classic).expect("runs");
                    lp.enter(|a| {
                        let v = a.local(&v);
                        String::from(&**a.to_string(v).expect("text"))
                    })
                };
                run(&format!("{PRELUDE}{{ {body} }}"));
                lp.run().expect("settles");
                assert_eq!(run("log.sort().join()"), *expected, "{name}, jit {jit}");
                assert_eq!(run("String(context.get())"), "undefined", "{name}, jit {jit}: a new task begins without one");
            });
        }
    }
}
