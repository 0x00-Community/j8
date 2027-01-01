//! What a loop in machine code reads again because it writes it, by whatever name: a value kept from before the write would be an old one. Everything
//! that is not written may be read once, before the loop.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the scripts that run one after the other, and the value of the last.
const CASES: [(&str, &[&str], &str); 10] = [
    (
        "a property read through one name and written through another",
        &["function f(a, b, n) { let s = 0; for (let i = 0; i < n; i++) { s += a.x; b.x = i; } return s; }
           const o = { x: 7 }; let r = 0; for (let k = 0; k < 20; k++) { o.x = 7; r = f(o, o, 300); } String(r)"],
        "44558",
    ),
    (
        "an object found through the property that is written",
        &["function f(o, a, b, n) { let s = 0; for (let i = 0; i < n; i++) { s += o.p.x; o.p = i & 1 ? a : b; } return s; }
           const a = { x: 1 }, b = { x: 10 }, o = { p: a }; let r = 0; for (let k = 0; k < 20; k++) { o.p = a; r = f(o, a, b, 300); } String(r)"],
        "1650",
    ),
    (
        "a method replaced under the loop that calls it",
        &["function one() { return 1; } function two() { return 2; }
           function f(o, n) { let s = 0; for (let i = 0; i < n; i++) { s += o.m(); o.m = i % 3 ? one : two; } return s; }
           const o = { m: one }; let r = 0; for (let k = 0; k < 20; k++) { o.m = one; r = f(o, 300); } String(r)"],
        "400",
    ),
    (
        "a variable written by one closure and read by another",
        &["function make() { let o = { x: 1 }; const all = [{ x: 1 }, { x: 5 }]; return { set(i) { o = all[i & 1]; }, get() { return o.x; } }; }
           function f(c, n) { let s = 0; for (let i = 0; i < n; i++) { s += c.get(); c.set(i); } return s; }
           let r = 0; for (let k = 0; k < 20; k++) r = f(make(), 300); String(r)"],
        "896",
    ),
    (
        "a variable of the function around, written in the loop and by a closure",
        &["function f(n) { let k = 0, s = 0; const up = () => { k += 2; }; for (let i = 0; i < n; i++) { up(); s += k; k--; s -= k; } return s * 1000 + k; }
           let r = 0; for (let i = 0; i < 20; i++) r = f(300); String(r)"],
        "300300",
    ),
    (
        "a script's variable, as the script and a function name it",
        &["let v = 0, s = 0; function up() { v = v + 1; } for (let i = 0; i < 3000; i++) { up(); s += v; v = v + 1; } String(s + '/' + v)"],
        "9000000/6000",
    ),
    (
        "a script's variable another script writes in its loop",
        &["let w = { x: 1 }; const ws = [{ x: 1 }, { x: 3 }]; function get() { return w.x; }", "let t = 0; for (let i = 0; i < 3000; i++) { w = ws[i & 1]; t += get(); } String(t)"],
        "6000",
    ),
    (
        "a script's variable read where it was not yet when the loop was compiled",
        &["let late = 0, u = 0; function read(i) { if (i < 2500) return 0; return late; } for (let i = 0; i < 3000; i++) { late = i; u += read(i); } String(u)"],
        "1374750",
    ),
    (
        "a property of the global object, by its name and through the object",
        &["var g = 1; function f(t, n) { let s = 0; for (let i = 0; i < n; i++) { s += g; t.g = i; s += g; g = i + 1; } return s; }
           let r = 0; for (let k = 0; k < 20; k++) { g = 1; r = f(globalThis, 300); } String(r)"],
        "89701",
    ),
    (
        "a function of the global object replaced under the loop",
        &["function h() { return 1; } const hs = [h, function () { return 4; }];
           function f(n) { let s = 0; for (let i = 0; i < n; i++) { s += h(); h = hs[i & 1]; } return s; }
           let r = 0; for (let k = 0; k < 20; k++) { h = hs[0]; r = f(300); } String(r)"],
        "747",
    ),
];

#[test]
fn what_a_loop_writes_it_reads_again() {
    let platform = DefaultPlatform::default();
    let mut bad = Vec::new();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled later", Some(50)), ("compiled late", Some(1000))] {
        for (what, scripts, want) in CASES {
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let context = isolate.create_context(&Builtins);
            let mut got = String::new();
            for text in scripts {
                let value = executor.eval(&mut isolate, &context, &Source { text, file: "memory.js" }).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                got = isolate.enter(&context, &executor, |a| {
                    let value = a.local(&value);
                    String::from(&**a.to_string(value).expect("a string"))
                });
            }
            if got != want {
                bad.push(format!("{what}, {how}: {got}, not {want}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
