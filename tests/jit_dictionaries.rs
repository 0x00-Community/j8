//! Objects with more properties than a shape is built up to, and such that lost one: a dictionary that instructions search by name becomes a
//! shape again, which the caches of the interpreter and machine code know; what is expected is what V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the body of a function and what it gives.
const CASES: [(&str, &str, &str); 8] = [
    (
        "methods, getters and setters of a prototype with many of them",
        "const mk = (n, more = '') => new Function(`return class { constructor(v) { this.v = v; } ${Array.from({ length: n }, (_, i) => `m${i}() { return this.v + ${i}; }`).join(' ')} ${more} }`)();
const out = []; for (const n of [3, 62, 64, 66, 130, 131, 132, 133, 140, 260, 300, 1022, 1030]) { const C = mk(n, 'get g() { return this.v * 2; } set g(x) { this.v = x; }'), last = new Function('o', `return o.m${n - 1}() + o.m0() + o.m${n >> 1}() + o.g`);
const os = [1, 2, 3].map((v) => new C(v)); let s = 0; for (let i = 0; i < 300; i++) { const o = os[i % 3]; s += last(o); o.g = i % 7; } out.push(s); }
return out.join();",
        "5355,32055,32955,33855,62655,62955,63555,63855,67155,121155,139155,464055,467655",
    ),
    (
        "a prototype that changes while its methods are called",
        "const mk = (n, more = '') => new Function(`return class { constructor(v) { this.v = v; } ${Array.from({ length: n }, (_, i) => `m${i}() { return this.v + ${i}; }`).join(' ')} ${more} }`)();
const C = mk(200), P = C.prototype, o = new C(1), call = (o) => o.m7() + o.m150() + (o.extra?.() ?? 0), out = []; let s = 0;
for (let i = 0; i < 1200; i++) { s += call(o); switch (i) { case 200: P.extra = () => 1000; break; case 400: P.m150 = function () { return 5; }; break; case 500: delete P.extra; break; case 600: delete P.m7; Object.prototype.m7 = () => 3; break; case 700: Object.defineProperty(P, 'm7', { get() { return () => 11; }, configurable: true }); break; case 900: o.m7 = () => 0; break; case 1000: delete o.m7; delete Object.prototype.m7; break; } if (i % 100 === 99) { out.push(s); s = 0; } }
return out.join();",
        "15900,15900,114900,115900,101446,2300,805,1592,1600,1600,1600,1600",
    ),
    (
        "one that changes more often than it is given a shape again",
        "const mk = (n, more = '') => new Function(`return class { constructor(v) { this.v = v; } ${Array.from({ length: n }, (_, i) => `m${i}() { return this.v + ${i}; }`).join(' ')} ${more} }`)();
const C = mk(70), P = C.prototype, o = new C(1); let s = 0; for (let i = 0; i < 60; i++) { P['x' + i] = i; for (let k = 0; k < 20; k++) s += o.m69() + o['x' + i] + (o.x3 ?? 0) + (o.x59 ?? 0); if (i % 2) delete P['x' + (i - 1)]; }
return [s, Object.getOwnPropertyNames(P).length, Object.getOwnPropertyNames(P).slice(-3)].join();",
        "124000,101,x55,x57,x59",
    ),
    (
        "objects that lost a property",
        "const mk = (i) => { const o = { a: i, b: 2, c: 3, d: 4, e: 5, f: 6 }; delete o.b; return o; }, get = (o) => o.a + o.f + (o.b ?? 100), put = (o, v) => { o.f = v; o.g = v; }; const os = Array.from({ length: 5 }, (_, i) => mk(i)); let s = 0;
for (let i = 0; i < 500; i++) { const o = os[i % 5]; s += get(o); put(o, i % 9); if (i % 50 === 0) { delete o.c; o.c = i; } } return [s, ...os.map((o) => JSON.stringify(o))].join();",
        r#"53010,{"a":0,"d":4,"e":5,"f":0,"g":0,"c":450},{"a":1,"c":3,"d":4,"e":5,"f":1,"g":1},{"a":2,"c":3,"d":4,"e":5,"f":2,"g":2},{"a":3,"c":3,"d":4,"e":5,"f":3,"g":3},{"a":4,"c":3,"d":4,"e":5,"f":4,"g":4}"#,
    ),
    (
        "many properties of an object itself, in the order they were added",
        "const o = {}; for (let i = 0; i < 400; i++) o['k' + (i * 7 % 400)] = i; o[5] = 'five'; o[1] = 'one'; const get = new Function('o', 'return o.k0 + o.k399 + o.k131 + o.k132 + o.k128 + o.k3'), put = new Function('o', 'v', 'o.k200 = v; o.k2 = v; o.k390 = v;'); let s = 0;
for (let i = 0; i < 400; i++) { s += get(o) + o.k200 + o.k390; put(o, i); } const ks = Object.keys(o); let t = ''; for (const k in o) if (t.length < 20) t += k; return [s, ks.length, ks.slice(0, 5), ks[200], ks.at(-1), t, JSON.stringify(o).length].join();",
        "478772,402,1,5,k0,k7,k14,k186,k393,15k0k7k14k21k28k35k42,4202",
    ),
    (
        "objects of a constructor that once made big ones",
        "const C = new Function(`return function C(big) { this.a0 = 0; this.a1 = 1; this.a2 = 2; this.a3 = 3; this.a4 = 4; this.a5 = 5; this.a6 = 6; if (big) { ${Array.from({ length: 220 }, (_, i) => `this.b${i} = ${i};`).join(' ')} } }`)();
const get = (o) => o.a5 + o.a6, put = (o, v) => { o.a5 = v; }, go = () => { const os = Array.from({ length: 20 }, () => new C(false)); let s = 0; for (let i = 0; i < 400; i++) { s += get(os[i % 20]); put(os[i % 20], i % 3); } return s + '/' + os.map((o) => o.a5 + o.a4 + o.a6).join(''); };
const before = go(); let b = 0; for (let i = 0; i < 70; i++) b += new C(true).b219; return [before, b, go()].join();",
        "2879/1210111210111210111210111210111210111210,15330,2879/1210111210111210111210111210111210111210",
    ),
    (
        "a big object that takes no more properties",
        "const mk = (n, more = '') => new Function(`return class { constructor(v) { this.v = v; } ${Array.from({ length: n }, (_, i) => `m${i}() { return this.v + ${i}; }`).join(' ')} ${more} }`)();
const C = mk(90), P = C.prototype, o = new C(1); let s = 0; const go = () => { for (let i = 0; i < 100; i++) s += o.m5() + o.m88(); }; go(); Object.freeze(P); go(); try { (function () { 'use strict'; P.m5 = 1; })(); } catch (e) { s += e.message; } P.m6 = 1; go(); return [s, Object.isFrozen(P), typeof P.m6].join();",
        "19000Cannot assign to read only property 'm5' of object '[object Object]'95959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595959595,true,function",
    ),
    (
        "globals beside big objects",
        "const o = {}; for (let i = 0; i < 150; i++) { o['p' + i] = i; globalThis['zg' + i] = i; } const f = new Function('o', 'return o.p140 + zg140 + zg3 + o.p3 + globalThis.zg149'); let s = 0; for (let i = 0; i < 300; i++) { s += f(o); if (i === 150) { delete globalThis.zg7; zg140 = 1; } if (i === 200) delete o.p7; } for (let i = 0; i < 150; i++) delete globalThis['zg' + i]; return String(s);",
        "109789",
    ),
];

#[test]
fn dictionaries_do_what_they_do_in_v8() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled soon", Some(2)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (what, body, want) in CASES {
                let text = format!("globalThis.got = new Function({body:?})()");
                js.eval(&Source { text: &text, file: "dictionaries.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            }
        });
    }
}
