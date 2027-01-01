//! Closures and what they capture, in machine code: each case gives what V8 gives, from the first call on, after some, and with the code made in the
//! background.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the script, and its value in V8.
const CASES: [(&str, &str, &str); 41] = [
    (
        "a context that is made in each round and stays in it",
        "const make = k => { let c = 0; return x => (c += x * k); }; let t = 0; for (let i = 0; i < 300; i++) { const f = make(i & 3); for (let j = 0; j < 20; j++) t = (t + f(j)) % 100003; } t",
        "98485",
    ),
    (
        "a context of the frame's own",
        "function run(n) { let c = 1; const f = x => { c = (c * 3 + x) % 1009; return c; }; let t = 0; for (let i = 0; i < n; i++) { c += 1; t += f(i) - c; t += c; } return t + ',' + c; } run(3000)",
        "1504972,805",
    ),
    (
        "two closures of two contexts, then of one",
        "const make = () => { let c = 0; return { add(x) { return (c += x); } }; }; const run = (p, q, n) => { let t = 0; for (let i = 0; i < n; i++) { p.add(2); t += q.add(-1); } return t; }; const a = make(), b = make(); [run(a, b, 1500), run(a, a, 1500), run(b, b, 1500), run(b, a, 1500), a.add(0), b.add(0)].join()",
        "-1125750,5625750,-1124250,5624250,3000,3000",
    ),
    ("a variable that is only read", "const make = k => x => x + k; const f = make(7); let t = 0; for (let i = 0; i < 3000; i++) t += f(i); t", "4519500"),
    (
        "a variable that one changes and another reads",
        "const make = () => { let c = 0; return [() => c, v => { c = v; }]; }; const [get, set] = make(); let t = 0; for (let i = 0; i < 3000; i++) { set(i * 2); t += get(); } t",
        "8997000",
    ),
    (
        "a context that gets out and is changed there",
        "const out = []; const make = () => { let c = 0; const f = () => ++c; out.push(v => { c += v; }); return f; }; let t = 0; for (let i = 0; i < 400; i++) { const f = make(); t += f(); out[i](10); t += f(); if (i > 0) { out[i - 1](1); t += f(); } } t",
        "10387",
    ),
    (
        "a context that gets out in one round of many",
        "const kept = []; let t = 0; for (let i = 0; i < 3000; i++) { let c = i; const f = () => c++; f(); if (i % 500 === 499) kept.push(f); t += f(); } t + ':' + kept.map(f => f() + f()).join()",
        "4501500:1003,2003,3003,4003,5003,6003",
    ),
    (
        "a new binding for each round",
        "const fs = []; for (let i = 0; i < 3000; i++) { fs.push(() => i); if (i % 7 === 0) i++; } fs.reduce((s, f) => s + f(), 0) + ',' + fs.length + ',' + fs[10]()",
        "3855858,2571,12",
    ),
    ("a binding that its closure changes in the round", "let t = 0; for (let i = 0; i < 3000; i++) { const skip = () => { i += 2; }; if (i % 5 === 0) skip(); t += i; } t", "2700900"),
    ("one var for all rounds", "var fs = []; for (var i = 0; i < 300; i++) fs.push(() => i); let t = 0; for (const f of fs) t += f(); t", "90000"),
    (
        "three scopes deep",
        "const a = x => { let p = x; return y => { let q = y; return z => { p += 1; q += p; return p * 3 + q * 5 + z; }; }; }; let t = 0; for (let i = 0; i < 300; i++) { const f = a(i)(i * 2); for (let j = 0; j < 10; j++) t = (t + f(j)) % 1000003; } t",
        "557196",
    ),
    (
        "parameters that are captured and written",
        "function make(a, b) { b += 1; return () => { a += b; return a; }; } let t = 0; for (let i = 0; i < 1000; i++) { const f = make(i, 2); t += f() + f(); } t",
        "1008000",
    ),
    (
        "`this` and `new.target` of the function around",
        "class P { constructor(k) { this.k = k; this.f = x => this.k * x; this.g = () => new.target === P; } run(n) { let t = 0; const h = x => this.f(x) + 1; for (let i = 0; i < n; i++) t += h(i); return t; } } const p = new P(3); p.run(3000) + ',' + p.g()",
        "13498500,true",
    ),
    ("the arguments of the function around", "function run() { const f = i => arguments[i % 3]; let t = 0; for (let i = 0; i < 3000; i++) t += f(i); return t; } run(1, 20, 300)", "321000"),
    ("two targets in turns", "const make = k => x => x * k; const g = x => x - 1; const fs = [make(2), g]; let t = 0; for (let i = 0; i < 3000; i++) t += fs[i & 1](i); t", "6745500"),
    (
        "one function in two contexts in turns",
        "const make = k => { let n = 0; return x => { n += k; return n + x; }; }; const fs = [make(1), make(100)]; let t = 0; for (let i = 0; i < 3000; i++) t += fs[i & 1](i); t",
        "118199250",
    ),
    ("another target half way", "let f = x => x + 1; let t = 0; for (let i = 0; i < 3000; i++) { if (i === 1500) f = x => x * 2; t += f(i); } t", "7874250"),
    ("another target that is no closure half way", "let f = x => x + 1; let t = 0; for (let i = 0; i < 3000; i++) { if (i === 1500) f = Math.sqrt; t += Math.floor(f(i)); } t", "1195814"),
    (
        "a closure that calls itself",
        "const make = () => { let calls = 0; const fib = n => { calls++; return n < 2 ? n : fib(n - 1) + fib(n - 2); }; return n => fib(n) + ',' + calls; }; make()(16)",
        "987,3193",
    ),
    (
        "two closures that call each other",
        "const make = () => { let n = 0; const even = x => (n++, x === 0 || odd(x - 1)); const odd = x => (n++, x !== 0 && even(x - 1)); return x => [even(x), n].join(); }; const f = make(); let t; for (let i = 0; i < 200; i++) t = f(i % 21); t",
        "true,2145",
    ),
    (
        "callbacks",
        "let calls = 0; const a = Array.from({ length: 2000 }, (_, i) => (i * 7919) % 2003); const k = 3; const b = a.map(x => { calls++; return x * k; }).filter(x => { calls++; return x % 2 === 0; }); b.sort((x, y) => { calls++; return y - x; }); [b.length, b[0], b[b.length - 1], b.reduce((s, x) => s + x, 0), calls > 4000].join()",
        "1001,6006,0,3008448,true",
    ),
    ("a callback that changes what its maker reads", "let t = 0; for (let r = 0; r < 300; r++) { let sum = 0; [1, 2, 3, 4].forEach(x => { sum += x * r; }); t += sum; } t", "448500"),
    (
        "an integer that grows past 32 bits",
        "const make = () => { let c = 1; return x => (c = c * 2 + x); }; const f = make(); let r = []; for (let i = 0; i < 600; i++) { const v = f(i & 1); if (i % 97 === 0) r.push(v); } r.join()",
        "2,4.2255020007607644e+29,6.695575184412459e+58,1.0609562376742114e+88,1.6811522643794977e+117,2.6638920962696466e+146,4.221105518474317e+175",
    ),
    ("a sum that grows past 32 bits", "const make = () => { let c = 0; return x => (c += x); }; const f = make(); let t; for (let i = 0; i < 3000; i++) t = f(i * 1000); t", "4498500000"),
    (
        "a number that becomes a string",
        "const make = () => { let c = 0; return x => (c += x); }; const f = make(); let t; for (let i = 0; i < 3000; i++) t = f(i === 2990 ? 'x' : 1); t",
        "2990x111111111",
    ),
    (
        "a number that becomes undefined, an object, a bigint",
        "const make = v => { let c = v; return x => { const was = c; c = x; return was; }; }; const f = make(0); const r = []; for (let i = 0; i < 3000; i++) { const v = f(i < 2900 ? i : [undefined, { toString: () => 'o' }, 7n, null][i & 3]); if (i > 2898 && i < 2906) r.push(String(v)); } r.join()",
        "2898,2899,undefined,o,7,null,undefined",
    ),
    (
        "negative zero and NaN",
        "const make = () => { let c = 0; return x => { c = c * x; return c; }; }; const f = make(); let n = 0; for (let i = 0; i < 3000; i++) { if (Object.is(f(i % 2 ? -1 : 1), -0)) n++; } n + ',' + f(NaN)",
        "1500,NaN",
    ),
    (
        "a variable read before it is set",
        "let n = 0; for (let i = 0; i < 1000; i++) { const f = () => v; try { f(); } catch (e) { if (e instanceof ReferenceError) n++; } let v = i; n += f() === i; } n",
        "2000",
    ),
    (
        "a constant that is written",
        "let n = 0; for (let i = 0; i < 1000; i++) { const v = i; const f = () => { v = 1; }; try { f(); } catch (e) { if (e instanceof TypeError) n++; } n += v === i; } n",
        "2000",
    ),
    (
        "an exception out of a closure",
        "const make = () => { let c = 0; return x => { c++; if (x % 100 === 99) throw c; return c; }; }; const f = make(); let t = 0; for (let i = 0; i < 3000; i++) { try { t += f(i); } catch (e) { t -= e; } } t",
        "4408500",
    ),
    (
        "closures that are compared and kept apart",
        "const make = () => { const f = () => 1; return f; }; let same = 0; let last; for (let i = 0; i < 3000; i++) { const f = make(); if (f === last) same++; if (f === f) same += 2; last = f; f.tag = i; } same + ',' + last.tag + ',' + last.name + ',' + last.length",
        "6000,2999,f,0",
    ),
    ("a generator's variables", "function* g(n) { let c = 0; const f = x => (c += x); for (let i = 0; i < n; i++) yield f(i); } let t = 0; for (const v of g(1000)) t += v; t", "166666500"),
    (
        "a closure made where collections run",
        "const kept = []; let t = 0; for (let i = 0; i < 20000; i++) { let c = { i }; const f = () => c.i++; f(); if (i % 1000 === 0) kept.push(f); t += f(); } t + ',' + kept.map(f => f()).join()",
        "200010000,2,1002,2002,3002,4002,5002,6002,7002,8002,9002,10002,11002,12002,13002,14002,15002,16002,17002,18002,19002",
    ),
    (
        "a product that is 0 of a negative number later",
        "const make = k => { let c = 0; return x => { c = x * k; return c; }; }; const f = make(0), g = make(3); let n = 0; for (let i = 0; i < 3000; i++) { const x = i < 2000 ? i : -i; if (Object.is(f(x), -0)) n++; if (Object.is(g(i < 2500 ? i & 1 : -0), -0)) n++; } n",
        "1500",
    ),
    (
        "a remainder of a number that falls below 0",
        "const make = m => { let c = 2000; return d => { c -= d; return c % m; }; }; const f = make(5); let n = 0, t = 0; for (let i = 0; i < 3000; i++) { const r = f(1); if (Object.is(r, -0)) n++; t += r; } n + ',' + t",
        "200,2000",
    ),
    (
        "a sum of what is not below 0 until it is",
        "let n = 0; for (let r = 0; r < 60; r++) { let c = 0; const add = x => { c += x; }; for (let j = 0; j < 50; j++) { add(r < 40 ? j & 3 : -(j & 3)); if (Object.is((c % 3), -0) || Object.is(c * 0, -0)) n++; } } n",
        "980",
    ),
    (
        "a counter that goes down past 0",
        "let n = 0; for (let r = 0; r < 60; r++) { let c = 5; const down = () => { c--; return c * 4 % 8; }; for (let j = 0; j < 40; j++) if (Object.is(down(), -0)) n++; } n",
        "1020",
    ),
    (
        "shifts and masks of negative numbers",
        "const make = k => x => [(x >> 1) % 2, (x >>> 1) % 2, (x & k) % 2, (x & -2) % 2].map(v => Object.is(v, -0) ? 1 : 0).join(''); const f = make(6); let t = 0; for (let i = 0; i < 1500; i++) t += Number(f(i < 1000 ? i : -i)) % 97; t + f(-8)",
        "80001001",
    ),
    (
        "variables of the script that a loop only writes",
        "let t = 0, u = 'none', k = 0; const f = x => x + 1; for (let r = 0; r < 100; r++) { for (let j = 0; j < 30; j++) { t = f(j); if (j === 31) u = j; } k += t; for (let j = 0; j < 0; j++) u = 'never'; } t + u + k",
        "30none3000",
    ),
    (
        "a variable that a loop writes before its declaration",
        "let n = 0; const f = () => { for (let j = 0; j < 3; j++) { v = j; } }; for (let i = 0; i < 400; i++) { try { f(); } catch (e) { n += e instanceof ReferenceError; } } let v = 9; f(); n + ',' + v",
        "400,2",
    ),
    (
        "a loop that is left by an exception with its variables written",
        "let t = 0, n = 0; const f = x => { if (x === 25) throw x; return x * 2; }; for (let r = 0; r < 200; r++) { try { for (let j = 0; j < 30; j++) t = f(j); } catch (e) { n += t; } } n",
        "9600",
    ),
];

#[test]
fn closures_give_what_v8_gives() {
    // After how many calls or rounds, and whether the script goes on meanwhile
    let tiers =
        [("interpreted", None), ("compiled at once", Some((0, false))), ("compiled after 16", Some((16, false))), ("compiled after 500", Some((500, false))), ("in the background", Some((64, true)))];
    for (how, jit) in tiers {
        for (name, text, want) in CASES {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let jit = jit.map(|(threshold, behind)| if behind { Jit::from(threshold).in_background() } else { Jit::from(threshold) });
            let executor = jit.into_iter().fold(Executor::default(), Executor::with_tier);
            let context = isolate.create_context(&Builtins);
            let got = executor.eval(&mut isolate, &context, &Source { text, file: "closures.js" }).unwrap_or_else(|e| panic!("{name}, {how}: {e:?}"));
            isolate.enter(&context, &executor, |a| {
                let got = a.local(&got);
                assert_eq!(&**a.to_string(got).expect("a string"), want, "{name}, {how}");
            });
        }
    }
}
