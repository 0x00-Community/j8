//! Calls of functions met at run time: the receiver, the arguments and the errors are the same however the call is made.

use std::num::NonZeroUsize;

use j8executor::Executor;
use j8platform::DefaultPlatform;

j8::runtime! {
    Calls{}
}

/// `L` keeps a function from being inlined; `many(f)` calls it often enough for it to be compiled.
const SETUP: &str = "const L = 'for (let k = 0; k < 1; k++) {}'; const many = (f) => { let r; for (let i = 0; i < 400; i++) r = f(i); return r; }; \
    const kind = (t) => t === globalThis ? 'global' : t === undefined ? 'undefined' : typeof t; const thrown = (f) => { try { return 'returned ' + f(); } catch (e) { return e.name; } };";

const CASES: [(&str, &str, &str); 24] = [
    ("an element's receiver is the array", "const h = [function () { return this === h; }, 7]; many(() => h[0]())", "true"),
    ("not inlined", "const h = [Function(L + 'return this.length')]; many(() => h[0]())", "1"),
    ("a sloppy function without a receiver", "const h = [Function('kind', L + 'return kind(this)')]; many(() => { const f = h[0]; return f(kind); })", "global"),
    ("a strict function without a receiver", "const h = [Function('kind', '\"use strict\";' + L + 'return kind(this)')]; many(() => { const f = h[0]; return f(kind); })", "undefined"),
    (
        "primitives are wrapped anew",
        "Number.prototype.me = function () { return typeof this + (this === this.valueOf()); }; Number.prototype.my = function () { 'use strict'; return typeof this; }; const n = [5, 6]; const r = many((i) => n[i & 1].me() + n[i & 1].my()); delete Number.prototype.me; delete Number.prototype.my; r",
        "objectfalsenumber",
    ),
    (
        "objects, then a primitive, then objects",
        "const f = function () { return typeof this; }; Object.prototype.me = f; const g = (o) => o.me(); const a = many(() => g({})); const b = many((i) => g(i % 7 ? {} : 's')); const c = g('s') + g(true); delete Object.prototype.me; [a, b, c].join()",
        "object,object,objectobject",
    ),
    (
        "an arrow function's and eval's this",
        "const o = { v: 3, a() { return (() => this.v)(); }, e: function () { return eval('this.v'); }, n: function () { return (() => () => this.v)()(); } }; const k = ['a', 'e', 'n']; many((i) => o[k[0]]() + o[k[1]]() + o[k[2]]())",
        "9",
    ),
    (
        "call, apply and bind",
        "const f = Function('kind', L + 'return kind(this)'); const b = f.bind(undefined, kind), c = f.bind(4, kind); many(() => [f.call(undefined, kind), f.apply(null, [kind]), f.call('s', kind), b(), c()].join())",
        "global,global,object,global,object",
    ),
    ("a class constructor is not called", "class A { constructor() { this.x = 1; } } const h = [A]; [thrown(() => many(() => h[0]())), many(() => new h[0]().x)].join()", "TypeError,1"),
    (
        "what cannot be called",
        "const h = [() => 1]; const f = () => h[0](); many(f); const r = [5, undefined, {}, 's'].map((x) => { h[0] = x; return thrown(f); }); h[0] = () => 2; r.join() + f()",
        "TypeError,TypeError,TypeError,TypeError2",
    ),
    (
        "too few and too many arguments",
        "const h = [function (a, b) { for (let k = 0; k < 1; k++) {} return a + ',' + b; }]; many(() => h[0]() + ';' + h[0](1) + ';' + h[0](1, 2, 3) + ';' + h[0](1, 2, 3, 4, 5))",
        "undefined,undefined;1,undefined;1,2;1,2",
    ),
    (
        "many closures of one function",
        "const make = (n) => function () { for (let k = 0; k < 1; k++) {} return n + this.v; }; let s = 0; for (let i = 0; i < 600; i++) { const o = { v: 1, f: make(i) }; s += o.f(); } s",
        "180300",
    ),
    (
        "one to six functions",
        "const fs = [0, 1, 2, 3, 4, 5].map((i) => Function(L + 'return ' + i + ' + this.length')); const out = []; for (let n = 1; n <= 6; n++) { let s = 0; const h = fs.slice(0, n); for (let i = 0; i < 600; i++) s += h[i % n](); out.push(s); } out.join()",
        "600,1500,2400,3300,4200,5100",
    ),
    (
        "a throw from the callee",
        "const h = [function (i) { for (let k = 0; k < 1; k++) {} if (i % 50 === 49) throw new RangeError(i); return this.length; }]; let n = 0, s = 0; for (let i = 0; i < 400; i++) { try { s += h[0](i); } catch (e) { n += e instanceof RangeError; } } [s, n].join()",
        "392,8",
    ),
    (
        "recursion until the stack ends",
        "const h = [function (n) { return n === 0 ? 0 : 1 + h[0](n - 1); }]; const a = many(() => h[0](20)); const e = thrown(() => h[0](1e7)); [a, e, h[0](30)].join()",
        "20,RangeError,30",
    ),
    (
        "a callee whose types change",
        "const h = [function (x) { let t = x; for (let k = 0; k < 2; k++) t += x; return t; }]; const r = [many(() => h[0](1)), many(() => h[0](0.5)), many(() => h[0]('a')), many(() => h[0](2147483647))]; r.join()",
        "3,1.5,aaa,6442450941",
    ),
    (
        "two functions in turn, without a receiver",
        "const h = [Function('kind', L + 'return kind(this)'), Function('kind', '\"use strict\";' + L + 'return kind(this)')]; let r = ''; for (let i = 0; i < 400; i++) { const f = h[i & 1]; const k = f(kind); if (i > 397) r += k; } r",
        "globalundefined",
    ),
    (
        "two functions in turn, on objects and primitives",
        "const p = Number.prototype; p.a = Function(L + 'return typeof this'); p.b = Function('\"use strict\";' + L + 'return typeof this'); const o = { a: p.a, b: p.b }, k = ['a', 'b']; const out = {}; for (let i = 0; i < 800; i++) { const v = i & 2 ? 5 : o; out[(i & 2) + k[i & 1] + v[k[i & 1]]()] = 1; } delete p.a; delete p.b; Object.keys(out).sort().join()",
        "0aobject,0bobject,2aobject,2bnumber",
    ),
    (
        "two functions in turn, with fewer and more parameters than arguments",
        "const h = [Function('a', 'b', 'c', 'd', L + 'return [a, b, c, d].join()'), Function('a', L + 'return a')]; const r = []; for (let i = 0; i < 400; i++) { const f = h[i & 1]; const x = [f(), f(1), f(1, 2, 3), f(1, 2, 3, 4), f(1, 2, 3, 4, 5)].join('|'); if (i > 397) r.push(x); } r.join(' ')",
        ",,,|1,,,|1,2,3,|1,2,3,4|1,2,3,4 |1|1|1|1",
    ),
    (
        "two functions in turn, whose types change again and again",
        "const h = [Function('x', L + 'return x + x'), Function('x', L + 'return x + 1')]; const v = [1, 0.5, 'a', 2147483647, true]; let bad = 0; for (let i = 0; i < 6000; i++) { const x = v[(i / 40 | 0) % 5]; const want = i & 1 ? x + 1 : x + x; if (h[i & 1](x) !== want) bad++; } bad",
        "0",
    ),
    (
        "two functions in turn, that throw",
        "const h = [Function('i', L + 'if (i % 50 === 48) throw new RangeError(i); return 1'), Function('i', L + 'if (i % 50 === 49) return null.x; return 2')]; let s = 0; const e = []; for (let i = 0; i < 400; i++) { try { s += h[i & 1](i); } catch (x) { e.push(x.name[0]); } } [s, e.join('')].join()",
        "576,RTRTRTRTRTRTRTRT",
    ),
    (
        "two functions in turn, that call each other until the stack ends",
        "const h = [(n) => n === 0 ? 0 : 1 + h[n & 1](n - 1), (n) => n === 0 ? 0 : 1 + h[n & 1](n - 1)]; const a = many((i) => h[i & 1](21)); const e = thrown(() => h[0](1e7)); [a, e, h[1](30)].join()",
        "21,RangeError,30",
    ),
    (
        "functions in turn that no machine code is called for",
        "const h = [function () { return arguments.length; }, function* () { yield this.length; }, async () => 1, class {}, (...r) => r.length]; let s = ''; for (let i = 0; i < 1000; i++) { let r; try { r = h[i % 5](1, 2, 3, 4); } catch (e) { r = e.name; } if (i > 994) s += [typeof r, i % 5 === 1 ? r.next().value : i % 5 === 2 ? r instanceof Promise : r] + ';'; } s",
        "number,4;object,5;object,true;string,TypeError;number,4;",
    ),
    (
        "functions in turn that see their arguments, or fill in what is missing",
        "const h = [Function('a', L + 'return arguments.length + \":\" + arguments[3]'), Function('a', '...r', L + 'return r.length + \":\" + r[2]'), Function('a', 'b = a + 1', 'c = b * 2', L + 'return a + b + c'), Function('a', 'b', L + 'return a + \":\" + b')]; const r = []; for (let i = 0; i < 800; i++) { const f = h[i & 3]; const x = [f(1), f(1, 5), f(1, 5, 6, 7)].join(); if (i > 795) r.push(x); } r.join(' ')",
        "1:undefined,2:undefined,4:7 0:undefined,1:undefined,3:7 7,16,12 1:undefined,1:5,1:5",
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
    let platform = Calls::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let rt = Calls::runtime(set, executor(calls)).expect("runtime");
        for (what, script, expect) in CASES {
            let got = rt.eval(&format!("(() => {{ {SETUP} return eval({script:?}); }})()"), "calls.js").unwrap_or_else(|e| panic!("{what} ({tier}) threw {e}"));
            assert_eq!(rt.text(&got), expect, "{what} ({tier})");
        }
    });
}

#[test]
fn calls_are_made_right() {
    check(None);
}

#[cfg(feature = "jit")]
#[test]
fn calls_are_made_right_compiled() {
    for calls in [0, 64] {
        check(Some(calls));
    }
}

/// Functions are made, compiled, called from code that stays and from code that goes with them, and dropped, while others are made.
#[test]
fn calls_reach_the_right_function_after_code_is_dropped() {
    for calls in [None, Some(0), Some(64)] {
        let platform = Calls::platform(DefaultPlatform::default());
        j8::EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let rt = Calls::runtime(set, executor(calls)).expect("runtime");
            let run = |script: &str| rt.text(&rt.eval(script, "calls.js").unwrap_or_else(|e| panic!("{calls:?} threw {e}")));
            run("globalThis.gone = []; globalThis.stay = (h) => h[0](1); globalThis.L = 'for (let k = 0; k < 1; k++) {}'; 0");
            for round in 0..20 {
                let sum = run(&format!(
                    "(() => {{ const h = [Function('x', L + 'return x + this.length + {round}')], go = Function('h', L + 'return h[0](1)'); gone.push(new WeakRef(h[0])); \
                     let s = 0; for (let i = 0; i < 200; i++) s += stay(h) + go(h); return s; }})()"
                ));
                assert_eq!(sum, (400 * (2 + round)).to_string(), "{calls:?}, round {round}");
                run("(() => { let junk = []; for (let i = 0; i < 40000; i++) junk = [i, { i }]; return junk.length; })()");
            }
            assert_eq!(run("gone.some((w) => w.deref() === undefined)"), "true", "{calls:?}: no function was dropped, so this tested nothing");
        });
    }
}
