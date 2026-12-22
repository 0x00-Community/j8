//! A property named `length` is cached like any other where it is one, and still computed where an object makes it up.

use std::num::NonZeroUsize;

use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    Lengths{}
}

/// Each reads or writes `length` at one place often enough for the place to have a cache and, with the JIT, machine code.
const CASES: [(&str, &str, &str); 14] = [
    ("own", "class B { constructor() { this.length = 0; } } const b = new B; for (let i = 0; i < N; i++) b.length++; b.length === N", "true"),
    ("shapes that differ", "const f = (o) => o.length; let s = 0; for (let i = 0; i < N; i++) s += f(i % 2 ? { length: 1 } : { a: 0, length: 2 }); s === N * 1.5", "true"),
    (
        "plain, array, string, typed",
        "const f = (o) => o.length; const all = [{ length: 1 }, [1, 2], 'abc', new Uint8Array(4), {}]; const r = []; for (let i = 0; i < N; i++) r[i % 5] = f(all[i % 5]); r.join()",
        "1,2,3,4,",
    ),
    (
        "functions",
        "const f = (o) => o.length; const g = (a, b) => 0; let s = 0; for (let i = 0; i < N; i++) s += f(g); Object.defineProperty(g, 'length', { value: 5 }); [s === 2 * N, f(g), delete g.length, f(g)].join()",
        "true,5,true,0",
    ),
    ("static", "class A { static length = 7 } class B extends A {} const f = (o) => o.length; let s = 0; for (let i = 0; i < N; i++) s += f(A); [s === 7 * N, f(B)].join()", "true,0"),
    (
        "proxy",
        "let n = 0; const p = new Proxy({ length: 3 }, { get: (t, k) => { n++; return t[k]; } }); const f = (o) => o.length; let s = f({ length: 3 }); for (let i = 1; i < N; i++) s += f(p); [s === 3 * N, n === N - 1].join()",
        "true,true",
    ),
    ("string object", "const f = (o) => o.length; const w = new String('four'); w.x = 1; let s = 0; for (let i = 0; i < N; i++) s += f(w); w.length = 9; [s === 4 * N, w.length].join()", "true,4"),
    (
        "arguments",
        "function g() { const a = arguments; let s = 0; for (let i = 0; i < N; i++) { s += a.length; if (i === N - 2) a.length = 9; } return [s === 2 * (N - 1) + 9, a.length].join(); } g(1, 2)",
        "true,9",
    ),
    (
        "getter on the prototype",
        "let k = 0; const p = { get length() { return ++k; } }; const o = Object.create(p); const f = (o) => o.length; let r; for (let i = 0; i < N; i++) r = f(o); [r === N, k === N].join()",
        "true,true",
    ),
    (
        "data on the prototype, changed",
        "const p = { length: 1 }; const o = Object.create(p); const f = (o) => o.length; for (let i = 0; i < N; i++) f(o); const a = f(o); p.length = 2; const b = f(o); o.length = 3; const c = f(o); delete o.length; delete p.length; [a, b, c, f(o)].join()",
        "1,2,3,",
    ),
    (
        "array as the prototype",
        "const p = [1, 2]; const o = Object.create(p); const f = (o) => o.length; for (let i = 0; i < N; i++) f(o); const a = f(o); p.push(3); const b = f(o); o.length = 7; [a, b, f(o), p.length].join()",
        "2,3,7,3",
    ),
    (
        "frozen",
        "const o = Object.freeze({ length: 1 }); const w = (o, v) => { 'use strict'; o.length = v; }; const ok = { length: 1 }; for (let i = 0; i < N; i++) w(ok, i); let e; try { w(o, 5); } catch (x) { e = x.name; } [ok.length === N - 1, e, o.length].join()",
        "true,TypeError,1",
    ),
    ("setter", "let got = 0; const o = { set length(v) { got += v; } }; const w = (o, v) => { o.length = v; }; for (let i = 0; i < N; i++) w(o, 1); [got === N, o.length].join()", "true,"),
    (
        "an array truncates",
        "const w = (o, v) => { o.length = v; }; const p = {}; for (let i = 0; i < N; i++) w(p, i); const a = [1, 2, 3]; w(a, 1); let e; try { w(a, -1); } catch (x) { e = x.name; } [p.length === N - 1, a.join('-'), a.length, e].join()",
        "true,1,1,RangeError",
    ),
];

#[cfg(feature = "jit")]
fn executor<'p>(calls: Option<u32>) -> Executor<'p> {
    calls.map_or_else(Executor::default, |n| Executor::default().with_tier(j8::jit::Jit::from(n)))
}

#[cfg(not(feature = "jit"))]
fn executor<'p>(_: Option<u32>) -> Executor<'p> {
    Executor::default()
}

/// With the JIT, a function is compiled after `calls` calls.
fn check(calls: Option<u32>) {
    let tier = calls.map_or("interpreter".into(), |n| format!("compiled after {n} calls"));
    let platform = Lengths::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Lengths::runtime(set, executor(calls)).expect("runtime");
        for (what, script, expect) in CASES {
            let got = rt.eval(&format!("(() => {{ const N = 2000; return eval({script:?}); }})()"), "length.js").unwrap_or_else(|e| panic!("{what} ({tier}) threw {e}"));
            assert_eq!(rt.text(&got), expect, "{what} ({tier})");
        }
    });
}

#[test]
fn length_is_read_and_written_as_the_object_has_it() {
    check(None);
}

#[cfg(feature = "jit")]
#[test]
fn length_is_read_and_written_as_the_object_has_it_compiled() {
    for calls in [0, 64] {
        check(Some(calls));
    }
}
