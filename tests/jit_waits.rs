//! The heap is collected in what machine code calls: the code has written down its frames before the call, and the interpreter goes on with them. Each
//! script keeps objects in the registers of machine code over calls that make garbage, and looks at them afterwards.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const THRESHOLD: NonZeroUsize = NonZeroUsize::new(64 << 10).unwrap();

/// `churn` makes garbage for a collection, in a native's callback: machine code that calls it waits for a native.
const PRELUDE: &str = r"
const make = (i) => ({ i, s: 'v' + i, inner: [i] });
const whole = (o, i) => o.i === i && o.s === 'v' + i && o.inner[0] === i;
const loop = (n) => { let t; for (let i = 0; i < n; i++) t = [i, { i }, 'x' + i]; return t[0]; };
let long = 3;
const churn = (v) => { Reflect.apply(loop, null, [long]); return v; };
const must = (ok, what) => { if (!ok) throw new Error('wrong: ' + what); };
const warm = (f) => { long = 3; for (let i = 0; i < 300; i++) f(i); long = 3000; for (let i = 0; i < 40; i++) f(i); };
";

/// Runs `body` interpreted and compiled: it has to be right, and compiled it has to be collected in about as often.
fn check(body: &str) {
    let ran = |threshold: Option<u32>| {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
        let executor = threshold.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
        let cx = isolate.create_context(&Builtins);
        let text = format!("{PRELUDE}\n{body}\n'ok'");
        let before = isolate.gc_cycles();
        let r = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "jit_waits.js" });
        let text = isolate.enter(&cx, &executor, |a| {
            let v = match r {
                Ok(r) => a.local(&r),
                Err(_) => a.take_exception(),
            };
            String::from(&**a.to_string(v).expect("ToString"))
        });
        assert_eq!(text, "ok", "threshold {threshold:?}");
        isolate.gc_cycles() - before
    };
    let interpreted = ran(None);
    assert!(interpreted >= 10, "{interpreted} collections prove nothing");
    for threshold in [1, 40] {
        let compiled = ran(Some(threshold));
        assert!(compiled * 2 >= interpreted, "threshold {threshold}: {compiled} collections, interpreted {interpreted}");
    }
}

#[test]
fn what_a_function_keeps_over_a_native() {
    check("warm((i) => { const o = make(i), n = i * 0.5, b = i > 7; churn(); must(whole(o, i) && n === i * 0.5 && b === i > 7, i); });");
}

#[test]
fn what_each_function_of_a_recursion_keeps() {
    check(
        "const down = (n, i) => { const o = make(n + i); const r = n === 0 ? churn(i) : down(n - 1, i); must(whole(o, n + i), n); return r + 1; };
         warm((i) => must(down(12, i) === i + 13, i));",
    );
}

#[test]
fn what_an_inlined_function_and_its_caller_keep() {
    check(
        "const add = (p, q) => { const o = make(p); churn(); return whole(o, p) ? p + q.i : NaN; };
         warm((i) => { const q = make(i); must(add(i, q) + add(i + 1, q) === 4 * i + 1 && whole(q, i), i); });",
    );
}

#[test]
fn an_object_that_is_not_made_yet() {
    check(
        "warm((i) => { const o = { i, in: { s: 'v' + i } }; churn(); must(o.i === i && o.in.s === 'v' + i, i); });
         warm((i) => { let n = i; const up = () => n++; churn(); up(); churn(); must(n === i + 1 && up() === i + 1, i); });",
    );
}

#[test]
fn a_loop_goes_on_behind_each_call() {
    check(
        "long = 300; const f = (n) => { const all = []; let sum = 0; for (let i = 0; i < n; i++) { const o = make(i); churn(); all.push(o); sum += o.i; } return all.every(whole) && sum; }; must(f(2000) === 1999000, 'sum');",
    );
}

#[test]
fn what_the_call_gives() {
    check(
        "const number = { valueOf() { churn(); return 2.5; } }, text = { toString() { churn(); return 'b'; } };
         const list = { [Symbol.iterator]() { return { n: 0, next() { churn(); return { done: this.n > 2, value: this.n++ }; } }; } };
         const sum = (a, b, c) => { churn(); return a + b + c; };
         class C { constructor(i) { churn(); this.o = make(i); } }
         warm((i) => {
           const o = make(i);
           must(Math.floor(number) === 2 && Math.max(number, 1) + 1 === 3.5, 'number');
           must('abc'.indexOf(text) === 1 && 'abc'.includes(text), 'text');
           must(sum(...list) === 3 && Array.from(list).length === 3, 'spread');
           must(whole(new C(i).o, i) && whole(Reflect.construct(C, [i]).o, i) && new Set(list).size === 3, 'constructed');
           must(whole(o, i), i);
         });",
    );
}

#[test]
fn what_is_thrown_after_a_collection_is_caught_where_it_was() {
    check(
        "const no = (i) => { const o = make(i); churn(); throw o; };
         const between = (i) => { const o = make(i + 1); try { Reflect.apply(no, null, [i]); } finally { must(whole(o, i + 1), 'finally'); } };
         const outer = (i) => { const o = make(i + 2); between(i); return o; };
         warm((i) => { const o = make(i); let e; try { outer(i); } catch (x) { e = x; } must(whole(e, i) && whole(o, i), i); });",
    );
}

#[test]
fn a_callee_that_is_replaced() {
    check(
        "globalThis.g = (i) => i + 1; const has = { m: (i) => i + 2 };
         const f = (i) => { const o = make(i); const r = g(i) + has.m(i); must(whole(o, i), i); return r; };
         warm((i) => must(f(i) === 2 * i + 3, i));
         g = (i) => churn(i + 1);
         warm((i) => must(f(i) === 2 * i + 3, i));
         has.m = (i) => { const o = make(i); churn(); return o.i + 2; };
         warm((i) => must(f(i) === 2 * i + 3, i));",
    );
}

/// `leaf` is compiled when all it calls is simple, so that its callers write nothing down for it; then that changes.
#[test]
fn a_function_that_starts_to_call_natives() {
    check(
        "const plain = (i) => i + 1; let other = plain;
         const leaf = (o, i) => { let n = 0; for (let k = 0; k < 2; k++) n += other(i); return n + o.i; };
         const middle = (i) => { const o = make(i); const r = leaf(o, i); must(whole(o, i), i); return r; };
         const f = (i) => { const o = make(i); const r = middle(i); churn(); must(whole(o, i), i); return r; };
         warm((i) => must(f(i) === 3 * i + 2, i));
         other = (i) => churn(i + 1);
         warm((i) => must(f(i) === 3 * i + 2, i));
         other = plain;
         warm((i) => must(f(i) === 3 * i + 2, i));
         other = (i) => { const o = make(i); churn(); return o.i + 1; };
         warm((i) => must(f(i) === 3 * i + 2, i));",
    );
}

#[test]
fn callbacks_that_are_machine_code() {
    check(
        "const inner = (v, i) => { const o = make(i); loop(long); must(whole(o, i), i); return v; };
         const list = [make(0), make(1), make(2)];
         warm((i) => {
           const o = make(i);
           must(list.map((v, k) => inner(v, k)).every(whole) && list.filter((v) => inner(v, 1)).length === 3, 'map');
           must(list.reduce((n, v) => n + inner(v, 2).i, 0) === 3 && whole(list.find((v) => inner(v, 2).i === 1), 1), 'reduce');
           must([...list].sort((a, b) => inner(b, 3).i - a.i).map((v) => v.i).join() === '2,1,0', 'sort');
           must(whole(o, i), i);
         });",
    );
}

/// The heap is collected between and in the calls for the elements, while each loop goes on with its array, what it makes and the element.
#[test]
fn what_the_loops_over_arrays_go_on_with() {
    check(
        "const some = (v) => { loop((long >> 2) + 1); return v; };
         const list = Array.from({ length: 12 }, (_, i) => make(i)), holes = [make(0), , make(2)];
         const seen = (walk) => { const all = []; walk((v) => all.push(some(v))); return all; };
         const same = (all, of) => all.length === of.length && all.every((v, k) => v === of[k] && whole(v, k));
         const round = (i) => {
           must(same(seen((f) => list.forEach((v) => { f(v); })), list), 'forEach');
           must(same(list.map((v) => some(v)), list) && list.map((v, k) => some(make(k))).every(whole), 'map');
           must(list.filter((v) => some(v).i & 1).map((v) => v.i).join() === '1,3,5,7,9,11' && same(list.filter((v) => some(v)), list), 'filter');
           must(list.some((v) => some(v).i === 9) && !list.some((v) => some(v).i === 12) && list.every((v, k) => some(v).i === k), 'some');
           must(list.find((v) => some(v).i === 7) === list[7] && list.findIndex((v) => some(v).i === 7) === 7, 'find');
           must(list.findLast((v) => some(v).i < 7) === list[6] && list.findLastIndex((v) => some(v).i < 0) === -1, 'findLast');
           must(list.reduce((s, v) => ({ n: s.n + some(v).i }), { n: i }).n === 66 + i && list.reduce((p, v) => some(v)) === list[11], 'reduce');
           must(list.reduceRight((s, v) => s + some(v).s, '').startsWith('v11v10v9') && list.reduceRight((p, v) => some(v)) === list[0], 'reduceRight');
           must(same(list.toReversed().sort((x, y) => some(x).i - y.i), list) && same([...list].sort((x, y) => some(x).i - y.i), list), 'sort');
           const h = holes.map((v) => some(v)); must(h.length === 3 && !(1 in h) && h[2] === holes[2], 'holes');
           const m = new Map(list.map((v) => [v, v.i])), ks = []; m.forEach((n, v, all) => { some(v); must(all === m && v.i === n, 'Map'); ks.push(v); }); must(same(ks, list), 'Map');
           const ss = []; new Set(list).forEach((v) => { ss.push(some(v)); }); must(same(ss, list), 'Set');
         };
         warm(round);",
    );
}

#[test]
fn a_callback_that_changes_the_array_it_is_called_for() {
    check(
        "const some = (v) => { loop((long >> 2) + 1); return v; };
         warm((i) => {
           const grows = [make(0), make(1), make(2)], got = [];
           grows.forEach((v, k) => { some(v); got.push(v.i); grows.push(make(9)); if (k === 0) grows[2] = make(5); });
           must(got.join() === '0,1,5' && grows.length === 6, 'grows');
           const shrinks = [make(0), make(1), make(2)];
           must(shrinks.map((v, k, all) => { some(v); all.length = 2; return v; }).filter((v) => v).length === 2, 'shrinks');
           let e; try { [make(1), make(2)].reduce((s, v) => { some(v); throw v; }); } catch (x) { e = x; }
           must(whole(e, 2), 'thrown');
           must([make(3)].map(() => [make(4)].map(() => some(make(5)))[0]).every((v) => whole(v, 5)), 'one in another');
         });",
    );
}

/// Loops over `list` whose callbacks are too short to look whether they are to stop. Each runs `X` first.
const SHORT: [&str; 12] = [
    "list.forEach((v) => { X; })",
    "list.map((v) => { X; return v; })",
    "list.filter((v) => { X; return v & 1; })",
    "list.some((v) => { X; return v < 0; })",
    "list.every((v) => { X; return v >= 0; })",
    "list.find((v) => { X; return v < 0; })",
    "list.findLastIndex((v) => { X; return v < 0; })",
    "list.reduce((s, v) => { X; return v; }, 0)",
    "list.reduceRight((s, v) => { X; return v; }, 0)",
    "[...list].sort((x, y) => { X; return y - x; })",
    "new Map(list.map((v) => [v, v])).forEach((v) => { X; })",
    "new Set(list).forEach((v) => { X; })",
];

/// Runs `case` with `x` in its callback over a list of 50000, once the callback is hot: what came of it, the collections meanwhile, and the calls.
fn run_short(threshold: Option<u32>, case: &str, x: &str) -> (Result<(), Error>, u64, usize) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: NonZeroUsize::new(1 << 20), ..CreateParams::default() });
    let executor = threshold.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
    let cx = isolate.create_context(&Builtins);
    isolate.enter(&cx, &executor, |a| {
        let stop = a.context.native(a.mc, |a, _, _| {
            a.stop.request();
            Ok(j8framework::Value::Undefined)
        });
        a.set_named(a.context.global.into(), "stop", stop.into()).expect("the global takes it");
    });
    let text = format!(
        "let n = 0, last, at = Infinity; const few = Array.from({{ length: 20 }}, (_, i) => i), many = Array.from({{ length: 50000 }}, (_, i) => i);
         const go = (list) => {{ {} }};
         for (let i = 0; i < 100; i++) go(few); n = 0; at = 5000;",
        case.replace('X', x)
    );
    executor.eval(&mut isolate, &cx, &Source { text: &text, file: "warm.js" }).expect("it warms up");
    let before = isolate.gc_cycles();
    let done = executor.eval(&mut isolate, &cx, &Source { text: "go(many); 0", file: "short.js" }).map(drop);
    let cycles = isolate.gc_cycles() - before;
    isolate.handle().cancel_terminate();
    let n = executor.eval(&mut isolate, &cx, &Source { text: "n", file: "calls.js" }).expect("it runs again");
    let n = isolate.enter(&cx, &executor, |a| {
        let n = a.local(&n);
        a.to_string(n).expect("a number").parse().expect("a count")
    });
    (done, cycles, n)
}

#[test]
fn a_termination_between_short_callbacks_ends_the_loop() {
    for threshold in [None, Some(1), Some(40)] {
        for case in SHORT {
            let (done, _, calls) = run_short(threshold, case, "if (++n === at) stop()");
            assert!(matches!(done, Err(Error::Terminated)), "{case}, threshold {threshold:?}: {done:?}");
            assert!((5000..5010).contains(&calls), "{case}, threshold {threshold:?}: {calls} calls");
        }
    }
}

/// The same when the callback stays in machine code: the loop itself runs into the stop, as it reads a hole.
#[test]
fn a_termination_outside_of_short_callbacks_ends_the_loop() {
    for threshold in [None, Some(1), Some(40)] {
        for case in SHORT.iter().filter(|case| case.starts_with("list.")) {
            let case = format!("if (list.length > 20) {{ Object.defineProperty(Array.prototype, 25000, {{ get: stop }}); delete list[25000]; }} {case}");
            let (done, _, calls) = run_short(threshold, &case, "n++");
            assert!(matches!(done, Err(Error::Terminated)), "{case}, threshold {threshold:?}: {done:?}, {calls} calls");
            assert!((24_990..25_010).contains(&calls), "{case}, threshold {threshold:?}: {calls} calls");
        }
    }
}

#[test]
fn garbage_of_short_callbacks_is_collected_within_the_loop() {
    for case in SHORT {
        let cycles = |threshold| {
            let (done, cycles, calls) = run_short(threshold, case, "n++; last = { n, v: [n, n, n, n, n, n, n, n, n, n, n, n, n, n, n, n] }");
            assert!(done.is_ok() && calls >= 49_999, "{case}, threshold {threshold:?}: {done:?}, {calls} calls");
            cycles
        };
        let interpreted = cycles(None);
        assert!(interpreted >= 5, "{case}: {interpreted} collections prove nothing");
        for threshold in [1, 40] {
            let compiled = cycles(Some(threshold));
            assert!(compiled * 2 >= interpreted, "{case}, threshold {threshold}: {compiled} collections, interpreted {interpreted}");
        }
    }
}
