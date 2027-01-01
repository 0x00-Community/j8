//! Global variables are read and written through caches, in the interpreter and in machine code: what a script sees
//! is the same however hot it is and whatever was done to the global object before.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

struct Case {
    what: &'static str,
    text: &'static str,
    want: &'static str,
}

const CASES: &[Case] = &[
    Case { what: "a loop over vars", text: "var s = 0; for (var i = 0; i < 5000; i++) s += i & 7; s + ',' + i", want: "17500,5000" },
    Case {
        what: "values of other types",
        text: "var a = 0.5, b = '', c; for (var i = 0; i < 3000; i++) { a *= 1.0001; b = i % 2 ? 'x' + i : i; c = i > 2998; } [a > 1, b, c].join()",
        want: "false,x2999,true",
    },
    Case {
        what: "another compiled function sees each store",
        text: "var g = 0; function r() { return g; } var bad = 0; for (var i = 0; i < 5000; i++) { g = i; if (r() !== i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a function that stores, called from a loop that reads",
        text: "var g = 0; function w(x) { g = x; } let bad = 0; for (let i = 0; i < 5000; i++) { w(i); if (g !== i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a store through globalThis",
        text: "var g = 0; function r() { return g; } let bad = 0; for (let i = 0; i < 5000; i++) { globalThis.g = i; if (r() !== i || g !== i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a store through an alias of the global object",
        text: "var g = 0; function r() { return g; } function w(o, i) { o.g = i; } let bad = 0; const o = [{ g: 1 }, globalThis]; for (let i = 0; i < 5000; i++) { w(o[1], i); if (r() !== i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "after a global was deleted and one redefined",
        text: "globalThis.t = 1; delete globalThis.t; Object.defineProperty(globalThis, 'escape', { enumerable: true }); var s = 0; for (var i = 0; i < 5000; i++) s += i & 7; [s, typeof t, typeof unescape].join()",
        want: "17500,undefined,function",
    },
    Case {
        what: "a cached global that is deleted",
        text: "globalThis.t = 1; function r() { return t; } let n = 0; for (let i = 0; i < 3000; i++) n += r(); delete globalThis.t; let e = ''; try { r(); } catch (x) { e = x.name; } n + e",
        want: "3000ReferenceError",
    },
    Case {
        what: "a hot store to a global made read-only",
        text: "globalThis.t = 0; function w(x) { t = x; } function s(x) { 'use strict'; t = x; } for (let i = 0; i < 3000; i++) { w(i); s(i); } Object.defineProperty(globalThis, 't', { writable: false }); w(-1); let e = ''; try { s(-2); } catch (x) { e = x.name; } t + e",
        want: "2999TypeError",
    },
    Case {
        what: "a hot global turned into an accessor",
        text: "globalThis.t = 0; let got = []; function w(x) { t = x; } function r() { return t; } for (let i = 0; i < 3000; i++) { w(i); r(); } Object.prototype.__defineSetter__.call(globalThis, 't', x => got.push(x)); Object.prototype.__defineGetter__.call(globalThis, 't', () => 'got'); w(7); r() + got",
        want: "got7",
    },
    Case {
        what: "globals added while the loop is hot",
        text: "var s = 0; for (var i = 0; i < 3000; i++) { s += i & 1; if (i % 10 === 0) globalThis['n' + i] = i; } [s, n2990, typeof n5].join()",
        want: "1500,2990,undefined",
    },
    Case {
        what: "an assignment that has nothing to assign to",
        text: "function s() { 'use strict'; nothere = 1; } let n = 0; for (let i = 0; i < 300; i++) try { s(); } catch (e) { n += e.name === 'ReferenceError'; } n + typeof nothere",
        want: "300undefined",
    },
    Case {
        what: "objects stored across collections",
        text: "var o = null; for (var i = 0; i < 60000; i++) { o = { i, prev: i % 100 ? o : null }; } let n = 0; for (let p = o; p; p = p.prev) n++; n + ',' + o.i",
        want: "100,59999",
    },
    Case {
        what: "a built-in constructor replaced while a loop uses it",
        text: "function r(n) { let old = 0, own = 0; for (let i = 0; i < n; i++) { if (i === 3000) globalThis.Map = class Own {}; const m = new Map(); if (m.constructor.name === 'Own') own++; else old++; } return old + ',' + own; } r(5000)",
        want: "3000,2000",
    },
    Case {
        what: "a built-in constructor deleted while a loop uses it",
        text: "let n = 0; function r() { for (let i = 0; i < 5000; i++) { if (i === 3000) delete globalThis.Map; new Map(); n++; } } let e = ''; try { r(); } catch (x) { e = x.name; } n + e + typeof Map",
        want: "3000ReferenceErrorundefined",
    },
    Case {
        what: "a built-in constructor turned into an accessor while a loop uses it",
        text: "let got = 0; const M = Map; function r(n) { let k = 0; for (let i = 0; i < n; i++) { if (i === 3000) Object.defineProperty(globalThis, 'Map', { get() { got++; return M; } }); k += new Map().size + 1; } return k; } r(5000) + ',' + got",
        want: "5000,2000",
    },
    Case {
        what: "a constructor that was a script's when the loop was compiled, then built in, then a script's again",
        text: "class Own { get size() { return 1; } } const built = Map; globalThis.K = Own; function r(n) { let k = 0; for (let i = 0; i < n; i++) k += new K().size === 0 ? 1 : 1000; return k; } const got = [r(5000)]; for (const C of [built, Own, built]) { K = C; got.push(r(3000)); } got.join()",
        want: "5000000,3000,3000000,3000",
    },
    Case {
        what: "a global read right after it was stored, among calls",
        text: "var g = 0; function r(n) { let bad = 0; for (let i = 0; i < n; i++) { g = new Map(); const m = g; if (new Set() === g || m !== g || g.size !== 0) bad++; g = i; if (g !== i) bad++; } return bad; } r(5000)",
        want: "0",
    },
    Case {
        what: "a global that what is called in the loop stores",
        text: "var g = 0; class P { constructor(x) { g = x; } } const all = [P, Map, P]; function r(n) { let bad = 0, last = 0; for (let i = 1; i < n; i++) { const C = all[i % 3]; new C(C === P ? i : undefined); if (C === P) last = i; if (g !== last) bad++; } return bad; } r(5000)",
        want: "0",
    },
    Case {
        what: "a let that the top level stores and a function reads",
        text: "let c = 0, bad = 0; function r() { return c; } for (let i = 1; i < 5000; i++) { c = i; if (r() !== i) bad++; c++; if (r() !== i + 1) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let that a function stores and the top level reads",
        text: "let c = 0, bad = 0; function w(x) { c = x; } for (let i = 1; i < 5000; i++) { w(i); if (c !== i) bad++; } bad + ',' + c",
        want: "0,4999",
    },
    Case {
        what: "a let that both store and read",
        text: "let c = 0, bad = 0; function add() { c += 2; return c; } for (let i = 0; i < 5000; i++) { c = i; if (add() !== i + 2 || c !== i + 2) bad++; c = -c; if (add() !== -i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let that functions alone store and read",
        text: "let c = 0; function add() { c++; } function r(n) { for (let i = 0; i < n; i++) { add(); c += 1; } return c; } r(5000) + ',' + c",
        want: "10000,10000",
    },
    Case {
        what: "a loop in a function over a let that the top level stores",
        text: "let c = 0, bad = 0; function sum() { let t = 0; for (let k = 0; k < 3; k++) t += c; return t; } for (let i = 1; i < 3000; i++) { c = i; if (sum() !== 3 * i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let reached through a setter, a getter, valueOf, an iterator and a proxy",
        text: "let c = 0, bad = 0; const o = { set v(x) { c = x; }, get v() { return c; }, valueOf() { return c; }, *[Symbol.iterator]() { yield c; c++; yield c; } }; const p = new Proxy({}, { get() { return c; }, set(t, k, x) { c = x; return true; } }); for (let i = 1; i < 2000; i++) { c = i; if (o.v !== i || +o !== i || p.q !== i) bad++; o.v = -i; if (c !== -i) bad++; p.q = i; if (c !== i || [...o].join() !== i + ',' + (i + 1) || c !== i + 1) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let stored before the top level throws, breaks and goes on",
        text: "let c = 0, bad = 0; function r() { return c; } for (let i = 1; i < 3000; i++) { try { c = i; if (i % 7 === 0) throw i; c = -i; } catch (e) { if (r() !== e) bad++; } for (;;) { c = i * 2; if (r() === i * 2) break; bad++; break; } if (r() !== i * 2) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let that changes its type",
        text: "let c = 0, bad = 0; function r() { return c; } const all = [1, 0.5, 'x', null, undefined, {}, 1n]; for (let i = 0; i < 5000; i++) { c = all[i % 7]; if (r() !== all[i % 7]) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a let that direct eval stores and reads",
        text: "let c = 0, bad = 0; function r() { return c; } function e(i) { eval('c = i'); return eval('c'); } for (let i = 1; i < 500; i++) { if (e(i) !== i || c !== i || r() !== i) bad++; eval('c = -i'); if (r() !== -i || c !== -i) bad++; } bad",
        want: "0",
    },
    Case {
        what: "a const, which stays",
        text: "const c = 7; let n = 0, thrown = 0; function r() { return c; } function w() { c = 1; } for (let i = 0; i < 3000; i++) { n += r(); try { w(); } catch (e) { thrown += e instanceof TypeError; } } n + ',' + thrown + ',' + c",
        want: "21000,3000,7",
    },
    Case {
        what: "a let before it is initialized",
        text: "let early = 0, kinds = 0; function r() { return c; } function w() { c = 1; } function t() { return typeof c; } for (let i = 0; i < 3000; i++) for (const f of [r, w, t]) try { f(); } catch (e) { early += e instanceof ReferenceError; } let c = 5; for (let i = 0; i < 3000; i++) kinds += r() === 5 && t() === 'number'; w(); early + ',' + kinds + ',' + r()",
        want: "9000,3000,1",
    },
    Case {
        what: "a class",
        text: "class A { v = 1; } let n = 0; function r() { return new A().v; } for (let i = 0; i < 3000; i++) { n += r(); if (i === 1499) A = class { v = 1000; }; } n",
        want: "1501500",
    },
    Case {
        what: "a function that is a let and changes",
        text: "let f = () => 1, n = 0; function r() { return f(); } for (let i = 0; i < 3000; i++) { if (i === 2000) f = () => 1000; n += r(); } n",
        want: "1002000",
    },
    Case {
        what: "the variable of the function around, stored and read by one within",
        text: "function r() { let c = 0, bad = 0; const get = () => c, set = x => { c = x; }; for (let i = 1; i < 5000; i++) { c = i; if (get() !== i) bad++; set(-i); if (c !== -i) bad++; } return bad; } r()",
        want: "0",
    },
];

fn executors<'e>() -> [(&'static str, Executor<'e>); 4] {
    [
        ("interpreter", Executor::default()),
        ("threshold 0", Executor::default().with_tier(j8jit::Jit::from(0))),
        ("threshold 64", Executor::default().with_tier(j8jit::Jit::from(64))),
        ("in the background", Executor::default().with_tier(j8jit::Jit::from(0).in_background())),
    ]
}

#[test]
fn globals_are_the_same_in_machine_code() {
    let platform = DefaultPlatform::default();
    let mut wrong = Vec::new();
    for case in CASES {
        for (how, executor) in executors() {
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let context = isolate.create_context(&Builtins);
            let got = match executor.eval(&mut isolate, &context, &Source { text: case.text, file: "globals.js" }) {
                Ok(v) => isolate.enter(&context, &executor, |a| {
                    let v = a.local(&v);
                    String::from(&**a.to_string(v).expect("a primitive"))
                }),
                Err(e) => format!("threw {e:?}"),
            };
            if got != case.want {
                wrong.push(format!("{} ({how}): {got}, not {}", case.what, case.want));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_later_script_hides_a_global_that_is_cached() {
    let platform = DefaultPlatform::default();
    let first = "function r(n) { let k = 0; for (let i = 0; i < n; i++) k += new Map().size === 0 ? 1 : 1000; return k; } r(5000)";
    for (declared, want) in [("let Map = class { size = 1; };", "5000,3000000"), ("const Map = class { size = 1; };", "5000,3000000"), ("let Other = 1;", "5000,3000")] {
        for (how, executor) in executors() {
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let context = isolate.create_context(&Builtins);
            let mut run = |text: &str| {
                let v = executor.eval(&mut isolate, &context, &Source { text, file: "globals.js" }).expect("the script runs");
                isolate.enter(&context, &executor, |a| {
                    let v = a.local(&v);
                    String::from(&**a.to_string(v).expect("a primitive"))
                })
            };
            let before = run(first);
            run(&format!("{declared} 0"));
            assert_eq!(format!("{before},{}", run("r(3000)")), want, "{declared} ({how})");
        }
    }
}

/// Each step is a script of its own.
#[test]
fn scripts_share_what_they_bind() {
    let many = (0..300).fold(String::new(), |s, i| s + &format!("let m{i} = {i};"));
    let cases: [(&str, &[(&str, &str)]); 7] = [
        (
            "a let that a later script stores",
            &[
                ("let c = 0; function r() { let t = 0; for (let i = 0; i < 3000; i++) t += c; return t; } r()", "0"),
                ("c = 2; r()", "6000"),
                ("for (let i = 0; i < 3000; i++) c = i; c + ',' + r()", "2999,8997000"),
            ],
        ),
        (
            "a let bound after the code that uses it was compiled",
            &[
                ("function r() { return c; } function w(x) { c = x; } let n = 0; for (let i = 0; i < 3000; i++) try { r(); } catch (e) { n += e instanceof ReferenceError; } n", "3000"),
                ("let c = 1; w(4); r() + ',' + c", "4,4"),
            ],
        ),
        (
            "a let that hides a var-like global that is cached",
            &[
                ("globalThis.g = 1; function r() { return g; } function w(x) { g = x; } let n = 0; for (let i = 0; i < 3000; i++) { w(i); n += r() === i; } n", "3000"),
                ("let g = 'mine'; r()", "mine"),
                ("w(5); g + ',' + globalThis.g", "5,2999"),
            ],
        ),
        (
            "a const that hides one",
            &[
                ("globalThis.g = 1; function r() { return g; } function w(x) { g = x; } for (let i = 0; i < 3000; i++) { w(i); r(); } r()", "2999"),
                ("const g = 'mine'; let e = ''; try { w(5); } catch (x) { e = x.name; } r() + e", "mineTypeError"),
            ],
        ),
        (
            "a property of the global object that comes after the let",
            &[("let c = 1; function r() { return c; } for (let i = 0; i < 3000; i++) r(); globalThis.c = 9; r()", "1"), ("c = 2; r() + ',' + globalThis.c", "2,9")],
        ),
        (
            "a let that stays uninitialized as its script throws",
            &[
                ("function r() { return typeof q === 'x' ? 0 : c; } 0", "0"),
                ("throw 1; let c = 1;", "threw"),
                ("let n = 0; for (let i = 0; i < 3000; i++) try { r(); } catch (e) { n += e instanceof ReferenceError; } n", "3000"),
            ],
        ),
        (
            "more bindings than an object keeps in a shape",
            &[(&many, ""), ("function r() { let t = 0; for (let i = 0; i < 1000; i++) { m299 = i; t += m299 + m0; } return t; } r() + ',' + m299 + ',' + m7", "499500,999,7")],
        ),
    ];
    let platform = DefaultPlatform::default();
    for (what, steps) in cases {
        for (how, executor) in executors() {
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            // Another realm that binds the same names differently
            let contexts = [isolate.create_context(&Builtins), isolate.create_context(&Builtins)];
            for (text, want) in steps {
                for context in &contexts {
                    let got = match executor.eval(&mut isolate, context, &Source { text, file: "globals.js" }) {
                        Ok(v) => isolate.enter(context, &executor, |a| {
                            let v = a.local(&v);
                            String::from(&**a.to_string(v).expect("a primitive"))
                        }),
                        Err(_) => String::from("threw"),
                    };
                    assert!(want.is_empty() || got == *want, "{what} ({how}): {got}, not {want}, from {text}");
                }
            }
        }
    }
}

/// Whether the global object, or an ordinary object with as many properties, is a dictionary after `text`.
fn dictionaries(text: &str) -> (bool, bool) {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let context = isolate.create_context(&Builtins);
    let v = executor.eval(&mut isolate, &context, &Source { text, file: "globals.js" }).expect("the script runs");
    isolate.enter(&context, &executor, |a| {
        let o = a.local(&v).as_object().expect("an object");
        (a.context.global.get().props().is_dict(), o.get().props().is_dict())
    })
}

const ORDINARY: &str = "const o = {}; for (let i = 0; i < 40; i++) o['p' + i] = i;";

#[test]
fn removing_a_global_keeps_the_others_cached() {
    let text = format!("{ORDINARY} globalThis.t = 1; delete globalThis.t; Object.defineProperty(globalThis, 'escape', {{ enumerable: true }}); delete o.p3; o");
    assert_eq!(dictionaries(&text), (false, true), "(the global object, an ordinary one) after a property was removed");
}

#[test]
fn a_huge_global_object_becomes_a_dictionary() {
    let text = format!("{ORDINARY} for (let i = 0; i < 2000; i++) globalThis['g' + i] = i; delete globalThis.g7; o");
    assert_eq!(dictionaries(&text), (true, false), "making a shape again for each of thousands of removals would cost too much");
}

#[test]
fn the_declarations_of_a_script_become_properties_of_the_global_object() {
    let own = "Object.keys(globalThis).filter(k => /^q\\d/.test(k)).join()";
    let many = (0..3000).map(|i| format!("function q{i}() {{ return {i}; }} var q{i}; ")).collect::<Vec<_>>().concat();
    let cases = [
        (format!("var q1, q2; function q3() {{}} var q1; {own}"), "q1,q2,q3"),
        (format!("var q1 = 5; function q1() {{ return 1; }} function q1() {{ return 2; }} var q1; {own} + typeof q1"), "q1number"),
        ("function q1() { return 1; } function q1() { return 2; } var q1; q1()".into(), "2"),
        ("var q1; let e = Object.getOwnPropertyDescriptor(globalThis, 'q1'); [e.value, e.enumerable, e.writable, e.configurable].join()".into(), ",true,true,false"),
        (format!("{many} let s = 0; for (let i = 0; i < 3000; i++) s += globalThis['q' + i](); s + ',' + Object.keys(globalThis).filter(k => /^q\\d/.test(k)).length"), "4498500,3000"),
        ("var parseInt, q1; typeof parseInt + typeof q1".into(), "functionundefined"),
        ("function undefined() {}".into(), "threw"),
        ("Object.preventExtensions(globalThis); let r = ''; try { (0, eval)('var q1, q2'); } catch (e) { r = e.name; } r + typeof q1".into(), "TypeErrorundefined"),
    ];
    let platform = DefaultPlatform::default();
    for (how, executor) in executors() {
        for (text, want) in &cases {
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let context = isolate.create_context(&Builtins);
            let got = match executor.eval(&mut isolate, &context, &Source { text, file: "declared.js" }) {
                Ok(v) => isolate.enter(&context, &executor, |a| {
                    let v = a.local(&v);
                    String::from(&**a.to_string(v).expect("a primitive"))
                }),
                Err(_) => "threw".into(),
            };
            assert_eq!(got, *want, "{how}: {}", &text[..text.len().min(120)]);
        }
    }
}
