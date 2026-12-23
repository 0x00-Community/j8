//! A generator runs inside the built-in that resumes it. Collections go on there, however long its body takes, and what the body and those around it hold stays whole.
use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{CreateParams, Isolate, ScriptKind, Source};
use j8platform::DefaultPlatform;

/// `churn` makes garbage past the threshold, and where `must` is set a collection has to run meanwhile; `calmly` lets it wait; `row` and `whole` make and check something to hold meanwhile.
const PRELUDE: &str = r"
const fail = [];
let finished = true, must = false;
const churn = () => { const before = generation(); let t = []; for (let i = 0; i < 6000; i++) { t.push({ i, s: 'x' + i }); if (t.length > 300) t = []; } if (must && generation() === before) fail.push('postponed'); };
const calmly = () => { const was = must; must = false; churn(); must = was; };
const row = i => ({ i, s: 'v' + i, inner: [i, 'w' + i] });
const whole = (o, i) => o.i === i && o.s === 'v' + i && o.inner[0] === i && o.inner[1] === 'w' + i;
const expect = (name, ok) => { if (!ok) fail.push(name); };
";

/// Bytecode asks for the next value: collections run in the body.
const FROM_BYTECODE: &[(&str, &str)] = &[
    (
        "values pass in and out",
        "function* g(first) { let got = first; for (let i = 0; i < 6; i++) { const mine = row(i); churn(); expect('sent ' + i, whole(got, 100 + i)); got = yield mine; expect('kept ' + i, whole(mine, i)); } return row(9); }
         const it = g(row(100)); for (let i = 0; i < 6; i++) { const held = row(50 + i), r = [held, it.next(row(100 + i))]; expect('out ' + i, whole(r[0], 50 + i) && whole(r[1].value, i) && !r[1].done); }
         const end = it.next(row(106)); expect('end', end.done && whole(end.value, 9));",
    ),
    (
        "delegation",
        "function* leaf(n) { for (let i = 0; i < 3; i++) { const mine = row(n + i); churn(); yield mine; expect('leaf', whole(mine, n + i)); } return row(n); }
         function* g() { for (let k = 0; k < 3; k++) { const mine = row(k), r = yield* leaf(10 * k); expect('returned', whole(r, 10 * k) && whole(mine, k)); } }
         let n = 0; for (const x of g()) { expect('delegated ' + n, whole(x, 10 * Math.floor(n / 3) + n % 3)); n++; } expect('count', n === 9);",
    ),
    (
        "throw and return",
        "const log = []; function* g() { const mine = row(1); try { yield 1; } catch (e) { churn(); expect('thrown in', whole(e, 7) && whole(mine, 1)); } finally { churn(); log.push('f'); }
           try { yield 2; } finally { churn(); expect('closing', whole(mine, 1)); log.push('r'); } }
         const it = g(); it.next(); expect('goes on', it.throw(row(7)).value === 2); const r = it.return(row(8)); expect('returned', r.done && whole(r.value, 8) && log.join() === 'f,r');
         function* bad() { const e = row(3); churn(); throw e; } const held = row(4); try { bad().next(); expect('no throw', false); } catch (e) { expect('out', whole(e, 3) && whole(held, 4)); }",
    ),
    (
        "a generator that resumes others",
        "function* inner(n) { while (true) { const mine = row(n); churn(); yield mine; } } function* g() { const its = [inner(1), inner(2)]; for (let i = 0; i < 4; i++) { const x = its[0].next().value, y = its[1].next().value; expect('both', whole(x, 1) && whole(y, 2)); yield [x, y]; } }
         for (const [x, y] of g()) expect('pair', whole(x, 1) && whole(y, 2));",
    ),
];

/// The same with promises: `finished` is set at the end of the microtasks.
const ASYNC: &[(&str, &str)] = &[
    ("async function", "finished = false; async function f(x) { const mine = row(1); churn(); expect('before', whole(mine, 1) && whole(x, 2)); const got = await row(3); churn(); expect('after', whole(got, 3) && whole(mine, 1) && whole(x, 2)); try { await Promise.reject(row(4)); } catch (e) { churn(); expect('rejected', whole(e, 4)); } return mine; }
         f(row(2)).then(v => { expect('result', whole(v, 1)); finished = true; });"),
    ("async generator", "finished = false; async function* g(first) { const mine = row(1); churn(); expect('first', whole(first, 2)); for (let i = 0; i < 3; i++) { const got = yield row(10 + i); churn(); expect('sent ' + i, whole(got, 20 + i) && whole(mine, 1)); await null; churn(); } return row(9); }
         (async () => { const it = g(row(2)), held = row(5); let r = await it.next(); for (let i = 0; i < 3; i++) { expect('out ' + i, whole(r.value, 10 + i) && !r.done && whole(held, 5)); r = await it.next(row(20 + i)); } expect('end', r.done && whole(r.value, 9));
           const q = g(row(2)), all = [q.next(), q.next(row(20)), q.return(row(7))]; const [a, b, c] = await Promise.all(all); expect('queued', whole(a.value, 10) && whole(b.value, 11) && c.done && whole(c.value, 7)); finished = true; })();"),
    ("for await", "finished = false; async function* g() { try { for (let i = 0; i < 4; i++) { const mine = row(i); churn(); yield mine; expect('kept', whole(mine, i)); } } finally { churn(); } } function* s() { for (let i = 0; i < 4; i++) { calmly(); yield Promise.resolve(row(i)); } }
         (async () => { for (const make of [g, s]) { let n = 0; for await (const x of make()) { const held = row(n); churn(); expect('item ' + n, whole(x, n) && whole(held, n)); n++; } expect('count', n === 4); } for await (const x of g()) break; finished = true; })();"),
];

/// Built-ins of Rust ask for it, and keep values of their own meanwhile.
const FROM_NATIVES: &[(&str, &str)] = &[
    (
        "Array.from",
        "function* g() { for (let i = 0; i < 6; i++) { churn(); yield row(i); } } const r = Array.from(g(), x => [x]); churn(); expect('all', r.length === 6 && r.every(([x], i) => whole(x, i)));",
    ),
    (
        "Map and Set",
        "function* g() { for (let i = 0; i < 6; i++) { churn(); yield [row(i), row(10 + i)]; } } const m = new Map(g()), s = new Set(g()); churn(); let i = 0; for (const [k, v] of m) { expect('entry', whole(k, i) && whole(v, 10 + i)); i++; } i = 0; for (const [k] of s) expect('member', whole(k, i++));",
    ),
    (
        "a comparator",
        "function* g() { while (true) { churn(); yield 0; } } const it = g(), a = Array.from({ length: 12 }, (_, i) => row(i)); a.sort(() => it.next().value); churn(); expect('sorted', a.every((x, i) => whole(x, i)));",
    ),
    (
        "Reflect.apply and bind",
        "function* g(x) { churn(); yield x; } const h = row(5), r = Reflect.apply(g(row(1)).next, g(row(1)), []), it = g(row(2)), n = it.next.bind(it); expect('applied', whole(r.value, 1) && whole(n().value, 2) && whole(h, 5));",
    ),
    (
        "a getter and a proxy",
        "function* g() { while (true) { churn(); yield 1; } } const it = g(), o = { a: row(1), get b() { it.next(); return 2; }, c: row(3) }; const t = JSON.parse(JSON.stringify(o)); expect('read', whole(t.a, 1) && t.b === 2 && whole(t.c, 3)); const p = new Proxy(row(4), { ownKeys(t) { it.next(); return Reflect.ownKeys(t); } }); expect('keys', Object.keys(p).join() === 'i,s,inner' && whole(p, 4));",
    ),
];

fn shown<'s>(a: &mut j8framework::Scope<'s, '_>, v: j8framework::Value<'s>) -> String {
    a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s))
}

#[expect(clippy::unnecessary_wraps, reason = "the shape of a native function")]
fn generation<'s>(a: &mut j8framework::Scope<'s, '_>, _: j8framework::Value<'s>, _: &[j8framework::Value<'s>]) -> Result<j8framework::Value<'s>, j8framework::Error> {
    #[expect(clippy::cast_precision_loss, reason = "a test counter")]
    Ok(j8framework::Value::Number(a.mc.generation() as f64))
}

fn run(jit: bool, threshold: usize, must: bool, body: &str) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: NonZeroUsize::new(threshold), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(8)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, |a| {
        let native = a.context.named_native(a.mc, generation, "generation", 0);
        a.set_named(a.context.global.into(), "generation", native.into()).expect("generation is set");
    });
    let before = isolate.gc_cycles();
    let mut said = String::new();
    for text in [&format!("{PRELUDE}\nmust = {must};\n{body}"), "!finished ? 'not finished' : fail.length === 0 ? 'ok' : 'lost: ' + fail.join('; ')"] {
        let r = executor.eval(&mut isolate, &cx, &Source { text, file: "generators.js" });
        said = isolate.enter(&cx, &executor, |a| match r {
            Ok(v) => {
                let v = a.local(&v);
                shown(a, v)
            }
            Err(e) => {
                let v = a.take_exception();
                format!("{e:?} {}", shown(a, v))
            }
        });
    }
    (said, isolate.gc_cycles() - before)
}

fn check(jit: bool) {
    // With the smallest threshold every block taken asks for a collection
    for threshold in [1, 256 << 10] {
        for (inside, cases) in [(true, FROM_BYTECODE), (true, ASYNC), (false, FROM_NATIVES)] {
            for (name, body) in cases {
                let (said, collections) = run(jit, threshold, inside && !jit, body);
                assert_eq!(said, "ok", "{name}, jit {jit}, threshold {threshold}, {collections} collections");
                assert!(collections > if inside && !jit { 5 } else { 0 }, "{name}, jit {jit}, threshold {threshold}: {collections} collections");
            }
        }
    }
}

#[test]
fn what_generators_hold_stays_whole_interpreted() {
    check(false);
}

#[test]
fn what_generators_hold_stays_whole_compiled() {
    check(true);
}

/// The whole program is in the body of one generator, which makes far more than the limit and keeps next to nothing.
#[test]
fn a_program_inside_a_generator_stays_under_its_limit() {
    let text = "function each(a, i) { let last; for (let k = 0; k < 4; k++) { a[k] = i; last = [i, { k }]; } return last[0]; }
        function* all(n) { const a = new Uint8Array(8); let sum = 0; for (let i = 0; i < n; i++) sum += each(a, i) & 1; return sum; } if (all(200000).next().value !== 100000) throw new Error('wrong sum')";
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default(), &WebAssembly::from(Builtins));
        js.set_heap_limit(NonZeroUsize::new(32 << 20), None);
        let before = js.enter(|a| a.mc.generation());
        let r = js.eval(&Source { text, file: "generators.js" }, ScriptKind::Classic).map(|_| ());
        assert!(r.is_ok(), "{:?}", r.err());
        let collections = js.enter(|a| a.mc.generation()) - before;
        assert!(collections > 4, "{collections} collections");
    });
}
