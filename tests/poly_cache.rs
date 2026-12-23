//! One place in a script that meets objects of several shapes: each keeps being read, written and called right, whatever changes.

use std::num::NonZeroUsize;

use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    Shapes{}
}

/// `of(i)` makes an object of the i-th shape, `each(f)` goes over 1 to 6 shapes many times.
const SETUP: &str = "const of = (i, x) => { const o = {}; for (let k = 0; k < i; k++) o['p' + k] = k; o.x = x; return o; }; \
    const each = (f) => { const r = []; for (let n = 1; n <= 6; n++) { let s = 0; for (let i = 0; i < 600; i++) s += f(i % n, i); r.push(s); } return r.join(); };";

const CASES: [(&str, &str, &str); 14] = [
    ("read", "const all = [0, 1, 2, 3, 4, 5].map((i) => of(i, i + 1)); each((i) => all[i].x)", "600,900,1200,1500,1800,2100"),
    (
        "write",
        "const all = [0, 1, 2, 3, 4, 5].map((i) => of(i, 0)); const r = each((i, v) => { all[i].x = v; return all[i].x; }); r + ';' + all.map((o) => o.x)",
        "179700,179700,179700,179700,179700,179700;594,595,596,597,598,599",
    ),
    ("add", "each((i, v) => { const o = of(i, 1); o.y = v; return o.y + Object.keys(o).length - i - 2; })", "179700,179700,179700,179700,179700,179700"),
    ("methods", "const all = [0, 1, 2, 3, 4, 5].map((i) => new (class { f() { return i + this.v; } v = 1; })); each((i) => all[i].f())", "600,900,1200,1500,1800,2100"),
    (
        "absent",
        "const all = [0, 1, 2, 3, 4, 5].map((i) => of(i, 0)); const r = each((i) => all[i].none === undefined ? 1 : 0); Object.prototype.none = 1; const late = all.map((o) => o.none); delete Object.prototype.none; r + ';' + late + ';' + all.map((o) => o.none)",
        "600,600,600,600,600,600;1,1,1,1,1,1;,,,,,",
    ),
    (
        "prototype changes",
        "class A { f() { return 1; } } class B { f() { return 2; } } const all = [new A, new B]; const g = (o) => o.f(); let s = 0; for (let i = 0; i < 600; i++) s += g(all[i % 2]); A.prototype.f = () => 10; const a = g(all[0]); Object.setPrototypeOf(all[1], A.prototype); const b = g(all[1]); all[0].f = () => 7; [s, a, b, g(all[0]), g(all[1])].join()",
        "900,10,10,7,10",
    ),
    (
        "delete, getter, freeze",
        "const g = (o) => o.x; const all = [of(0, 1), of(1, 2), of(2, 3)]; let s = 0; for (let i = 0; i < 600; i++) s += g(all[i % 3]); delete all[0].x; Object.defineProperty(all[1], 'x', { get: () => 20 }); Object.freeze(all[2]); const w = (o, v) => { o.x = v; }; for (let i = 0; i < 90; i++) w(of(2, 0), i); w(all[2], 9); [s, g(all[0]), g(all[1]), g(all[2])].join()",
        "1200,,20,3",
    ),
    (
        "strings and objects at one place",
        "const f = (o) => o.length; const c = (s) => s.at(0); const all = ['abc', { length: 5 }, [1, 2], 'z']; let s = 0; for (let i = 0; i < 800; i++) s += f(all[i % 4]); const t = []; for (let i = 0; i < 300; i++) t[i % 3] = c(['xy', [7], { at: () => 9 }][i % 3]); s + ';' + t",
        "2200;x,7,9",
    ),
    (
        "primitives",
        "Number.prototype.k = 1; Boolean.prototype.k = 2; String.prototype.k = 3; const f = (v) => v.k; let s = 0; for (let i = 0; i < 600; i++) s += f([1, true, 'a'][i % 3]); delete Number.prototype.k; const r = [s, f(1), f(true), f('a')].join(); delete Boolean.prototype.k; delete String.prototype.k; r + f('a')",
        "1200,,2,3undefined",
    ),
    (
        "an object with a shape of an array's",
        "const f = (o) => o.none; const w = (o, v) => { o.length = v; }; for (let i = 0; i < 300; i++) { f({}); w({}, i); } const a = [1, 2, 3]; w(a, 2); [a.join('-'), a.length, Object.keys(a).join(), f(a)].join()",
        "1-2,2,0,1,",
    ),
    (
        "a prototype with length",
        "const p = { length: 7 }; const f = (o) => o.length; for (let i = 0; i < 300; i++) f(Object.create(p)); const a = [1]; Object.setPrototypeOf(a, p); [f(Object.create(p)), f(a), f(Object.create(a))].join()",
        "7,1,1",
    ),
    (
        "read only on the prototype",
        "const p = Object.freeze({ x: 1 }); const w = (o) => { 'use strict'; o.x = 2; }; for (let i = 0; i < 300; i++) w({}); let e; try { w(Object.create(p)); } catch (x) { e = x.name; } const q = {}; Object.preventExtensions(q); let e2; try { w(q); } catch (x) { e2 = x.name; } [e, e2].join()",
        "TypeError,TypeError",
    ),
    (
        "after collections",
        "const all = [0, 1, 2, 3].map((i) => of(i, i + 1)); const f = (o) => o.x; let s = 0; for (let r = 0; r < 40; r++) { for (let i = 0; i < 40; i++) s += f(all[i % 4]); let junk = []; for (let i = 0; i < 4000; i++) junk.push(of(i % 6, { i })); s += f(junk[5]).i; } s",
        "4200",
    ),
    (
        "in order",
        "const f = (o) => { o.b = 1; o.a = 2; return Object.keys(o).join(''); }; const r = new Set(); for (let i = 0; i < 300; i++) { r.add(f({})); r.add(f({ a: 0 })); r.add(f({ c: 0 })); } [...r].join()",
        "ba,ab,cba",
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
    let platform = Shapes::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Shapes::runtime(set, executor(calls)).expect("runtime");
        for (what, script, expect) in CASES {
            let got = rt.eval(&format!("(() => {{ {SETUP} return eval({script:?}); }})()"), "shapes.js").unwrap_or_else(|e| panic!("{what} ({tier}) threw {e}"));
            assert_eq!(rt.text(&got), expect, "{what} ({tier})");
        }
    });
}

#[test]
fn each_shape_is_served_right() {
    check(None);
}

#[cfg(feature = "jit")]
#[test]
fn each_shape_is_served_right_compiled() {
    for calls in [0, 64] {
        check(Some(calls));
    }
}
