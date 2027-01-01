//! A getter runs once for each time the code asks for the property, compiled or not: what it gives is no value to keep, and code that goes back to the
//! interpreter has not run it yet.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// `n` counts the runs of the getter and picks what `h` gives in turns.
const SETUP: &str = "let n = 0, s = 0; const f = () => 1, h = [() => 1, () => 2], slow = [0, 0].map((_, i) => Function('for (let k = 0; k < 1; k++) {} return ' + (i + 1)));
    const global = (get) => Object.defineProperty(globalThis, 'g', { get, configurable: true });";

/// What it shows, a script, and what it gives.
const CASES: [(&str, &str, &str); 20] = [
    ("a global, one function", "global(() => { n++; return f; }); for (let i = 0; i < 400; i++) s += g(); [s, n].join()", "400,400"),
    ("a global, two functions in turn", "global(() => h[n++ & 1]); for (let i = 0; i < 400; i++) s += g(); [s, n].join()", "600,400"),
    ("a global, two functions in turn, called in a function", "global(() => h[n++ & 1]); const c = () => g(); for (let i = 0; i < 400; i++) s += c(); [s, n].join()", "600,400"),
    ("a global, two functions that are not inlined", "global(() => slow[n++ & 1]); const c = () => g(); for (let i = 0; i < 400; i++) s += c(); [s, n].join()", "600,400"),
    ("a global, no function at last", "global(() => n++ === 399 ? 5 : f); const c = () => g(); let e; try { for (let i = 0; i < 400; i++) s += c(); } catch (x) { e = x.name; } [s, n, e].join()", "399,400,TypeError"),
    ("a global, read twice in an expression", "global(() => ++n); const c = () => g * 1000 + g; let r; for (let i = 0; i < 400; i++) r = c(); [r, n].join()", "799800,800"),
    ("a global, read in a loop", "global(() => ++n); const c = () => { let t = 0; for (let i = 0; i < 10; i++) t += g; return t; }; let r; for (let i = 0; i < 400; i++) r = c(); [r, n].join()", "39955,4000"),
    ("a global, asked for its type", "global(() => n++ & 1 ? 's' : 1); let r = ''; for (let i = 0; i < 400; i++) r = typeof g + typeof g; [r, n].join()", "numberstring,800"),
    ("a global that throws now and then", "global(() => { if (n++ % 4 === 3) throw new RangeError(n); return f; }); const c = () => g(); let e = 0; for (let i = 0; i < 400; i++) { try { s += c(); } catch (x) { e += x instanceof RangeError; } } [s, n, e].join()", "300,400,100"),
    ("a global that is a value first", "globalThis.g = f; const c = () => g(); for (let i = 0; i < 400; i++) { if (i === 200) global(() => h[n++ & 1]); s += c(); } [s, n].join()", "500,200"),
    ("a global that is a getter first", "global(() => h[n++ & 1]); const c = () => g(); for (let i = 0; i < 400; i++) { if (i === 200) Object.defineProperty(globalThis, 'g', { value: f }); s += c(); } [s, n].join()", "500,200"),
    ("a number that is a value first", "globalThis.g = 7; const c = () => g + 1; for (let i = 0; i < 400; i++) { if (i === 200) global(() => ++n); s += c(); } [s, n].join()", "21900,200"),
    ("a getter the global object inherits", "Object.defineProperty(Object.prototype, 'g', { get() { return ++n; }, configurable: true }); const c = () => g; for (let i = 0; i < 400; i++) s += c(); delete Object.prototype.g; [s, n].join()", "80200,400"),
    ("a global that is gone and comes back", "const c = () => g; let e = 0; for (let i = 0; i < 400; i++) { if (i % 100 === 50) globalThis.g = i; if (i % 100 === 0) delete globalThis.g; try { s += c(); } catch (x) { e += x instanceof ReferenceError; } } [s, e].join()", "40000,200"),
    ("a member, one function", "const o = { get g() { n++; return f; } }; for (let i = 0; i < 400; i++) s += o.g(); [s, n].join()", "400,400"),
    ("a member, two functions in turn", "const o = { get g() { return h[n++ & 1]; } }; const c = () => o.g(); for (let i = 0; i < 400; i++) s += c(); [s, n].join()", "600,400"),
    ("a member, two functions that are not inlined", "const o = { get g() { return slow[n++ & 1]; } }; const c = () => o.g(); for (let i = 0; i < 400; i++) s += c(); [s, n].join()", "600,400"),
    ("a member, no function at last", "const o = { get g() { return n++ === 399 ? 5 : f; } }; const c = () => o.g(); let e; try { for (let i = 0; i < 400; i++) s += c(); } catch (x) { e = x.name; } [s, n, e].join()", "399,400,TypeError"),
    ("a member that is a value first", "const o = { g: f }; const c = () => o.g(); for (let i = 0; i < 400; i++) { if (i === 200) Object.defineProperty(o, 'g', { get() { return h[n++ & 1]; } }); s += c(); } [s, n].join()", "500,200"),
    ("a member of a proxy", "const o = new Proxy({}, { get() { return h[n++ & 1]; } }); const c = () => o.g(); for (let i = 0; i < 400; i++) s += c(); [s, n].join()", "600,400"),
];

#[test]
fn a_getter_runs_once_each_time() {
    let mut bad = Vec::new();
    for (what, script, expect) in CASES {
        for calls in [None, Some(0), Some(2), Some(64)] {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let executor = calls.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let cx = isolate.create_context(&Builtins);
            let text = format!("{SETUP} {script}");
            let r = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "getters.js" });
            let got = isolate.enter(&cx, &executor, |a| {
                let v = r.map_or_else(|_| a.take_exception(), |g| a.local(&g));
                String::from(&**a.to_string(v).expect("a string"))
            });
            if got != expect {
                bad.push(format!("{what}, compiled after {calls:?} calls: {got}, not {expect}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
