//! What a loop in machine code hands back when a collection stops it: a script has no context, a function that needs one has, and both have to
//! come out of the registers as the interpreter keeps them.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, and a script that throws unless all went well. The second loop allocates enough to be stopped for a collection.
const CASES: [(&str, &str); 3] = [
    (
        "no context is not taken for a pointer after a loop that made closures",
        "var n = 0, junk; function keep(f) { n += f(); }
         for (var r = 0; r < 3; r++) { for (var i = 0; i < 200; i++) keep(() => 1); for (var j = 0; j < 40000; j++) junk = [j, { j }]; }
         if (n !== 600) throw new Error('n is ' + n);",
    ),
    (
        "closures made before and after a loop see the script's variables",
        "var n = 0, junk, fs = [];
         for (var r = 0; r < 3; r++) { for (var i = 0; i < 200; i++) fs[i] = () => ++n; for (var j = 0; j < 40000; j++) junk = [j, { j }]; fs.forEach(f => f()); }
         if (n !== 600) throw new Error('n is ' + n);",
    ),
    (
        "a context that is there stays the same one",
        "function outer(n) { let sum = 0, junk; const add = v => { sum += v; };
           for (let r = 0; r < 3; r++) { let own = r; for (let i = 0; i < 200; i++) add((() => own)()); for (let j = 0; j < 40000; j++) junk = [j, { j }]; own++; add(own); }
           return sum + n + junk[0]; }
         if (outer(1) !== 40606) throw new Error('it is ' + outer(1));",
    ),
];

/// Two closures, whose contexts are one or two, write and read a variable in turns: each has to see what was written to its own, and nothing else.
const SHARED: [(&str, &str); 7] = [
    (
        "one closure, loaded anew in each round",
        "class C { add(x) { n += x; return n; } } let n = 0; const c = new C; let t = 0;
         for (let i = 0; i < 3000; i++) { c.add(1); t += c.add(2); }
         if (n !== 9000 || t !== 13504500) throw new Error(n + ' ' + t);",
    ),
    (
        "two functions made in one scope",
        "const make = () => { let c = 0; return { inc(x) { c += x; }, get() { return c; } }; }; const o = make(); let t = 0;
         for (let i = 0; i < 3000; i++) { o.inc(2); t += o.get(); o.inc(-1); t -= o.get(); }
         if (o.get() !== 3000 || t !== 3000) throw new Error(o.get() + ' ' + t);",
    ),
    (
        "one function made in two scopes",
        "const make = () => { let c = 0; return { inc(x) { c += x; return c; } }; }; const a = make(), b = make(); let t = 0;
         for (let i = 0; i < 3000; i++) { a.inc(3); t += b.inc(1); t -= a.inc(-1); }
         if (a.inc(0) !== 6000 || b.inc(0) !== 3000 || t !== -4501500) throw new Error(a.inc(0) + ' ' + b.inc(0) + ' ' + t);",
    ),
    (
        "one scope at first, two later",
        "const make = () => { let c = 0; return { inc(x) { c += x; return c; } }; }; const a = make(), b = make(); let t = 0;
         const run = (p, q, n) => { for (let i = 0; i < n; i++) { p.inc(2); t += q.inc(1); } };
         run(a, a, 2000); run(a, b, 2000); run(b, b, 2000); run(b, a, 2000);
         if (a.inc(0) !== 12000 || b.inc(0) !== 12000) throw new Error(a.inc(0) + ' ' + b.inc(0));
         if (t !== 40008000) throw new Error('t is ' + t);",
    ),
    (
        "the scope around two others",
        "const make = () => { let c = 0; const one = () => { let own = 1; return { f() { c += own; return c; } }; }; return [one(), one(), () => c]; };
         const [p, q, get] = make(); let t = 0;
         for (let i = 0; i < 3000; i++) { p.f(); t += q.f() - get(); }
         if (get() !== 6000 || t !== 0) throw new Error(get() + ' ' + t);",
    ),
    (
        "the function that runs writes the variable too",
        "function outer() { let c = 0; const o = { inc() { c++; } }; for (let i = 0; i < 3000; i++) { c += 2; o.inc(); if (c !== 3 * (i + 1)) throw new Error(i + ' ' + c); } return c; }
         if (outer() !== 9000) throw new Error('wrong');",
    ),
    (
        "what is thrown out of the loop leaves the variable written",
        "const make = () => { let c = 0; return { inc() { c++; }, stop(n) { if (c === n) throw c; }, get() { return c; } }; }; const o = make(); let got;
         try { for (;;) { o.inc(); o.stop(3000); } } catch (e) { got = e; }
         if (got !== 3000 || o.get() !== 3000) throw new Error(got + ' ' + o.get());",
    ),
];

/// The store behind the global object gets levels once it has more than 132 properties, which a page's has, and keeps them
/// when some are removed.
const GLOBAL: [(&str, &str); 1] = [(
    "a global object of many properties is read and written as an object and by its names",
    "const N = 200
         for (let i = 0; i < N; i++) Object.defineProperty(globalThis, 'p' + i, { value: i, writable: true, configurable: true, enumerable: i % 2 === 0 })
         const g = globalThis
         function read() { return g.p3 + g.p199 }
         function write(v) { g.p3 = v; g.p199 = v + 1 }
         function mixed(v) { p3 = v; const a = g.p3; g.p3 = v + 1; const b = p3; p199 = v + 2; const c = g.p199; g.p199 = v + 3; return a + b * 10 + c * 100 + p199 * 1000 }
         function loop(n) { let t = 0; for (let i = 0; i < n; i++) { g.p3 = i; t += p3; p3 = i + 1; t += g.p3 } return t }
         class P { get up() { return g.p150 } }
         const child = Object.create(globalThis)
         function inherited() { return child.p150 + child.p2 }
         let bad = {}
         function is(k, a, b) { if (a !== b && !(k in bad)) bad[k] = String(a) + ' for ' + String(b) }
         for (let i = 0; i < 1200; i++) {
           write(i); is('read', read(), 2 * i + 1)
           is('mixed', mixed(i), i + (i + 1) * 10 + (i + 2) * 100 + (i + 3) * 1000)
           is('loop', loop(3), 0 + 1 + 1 + 2 + 2 + 3)
           is('getter', new P().up, 150)
           is('inherited', inherited(), 152)
           if (i === 600) { g.extra = 1 }
           if (i === 750) { for (let k = 5; k < 140; k++) delete g['p' + k] }
           if (i === 900) { for (let k = 5; k < 140; k++) g['p' + k] = k }
           if (i === 1050) { Object.defineProperty(g, 'p150', { get() { return 150 } }) }
         }
         if (Object.keys(bad).length) throw new Error(JSON.stringify(bad));",
)];

#[test]
fn contexts_survive_a_collection_that_stops_a_loop() {
    all_run(&CASES);
}

#[test]
fn closures_see_each_others_writes_where_they_share_a_context_only() {
    all_run(&SHARED);
}

#[test]
fn a_global_object_of_many_properties_is_an_object_like_others() {
    all_run(&GLOBAL);
}

fn all_run(cases: &[(&str, &str)]) {
    for threshold in [0, 64] {
        for (name, text) in cases {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let executor = Executor::default().with_tier(Jit::from(threshold));
            let context = isolate.create_context(&Builtins);
            let done = executor.eval(&mut isolate, &context, &Source { text, file: "context.js" });
            assert!(done.is_ok(), "{name}, compiled after {threshold}: {:?}", done.err());
        }
    }
}
