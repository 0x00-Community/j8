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

#[test]
fn contexts_survive_a_collection_that_stops_a_loop() {
    for threshold in [0, 64] {
        for (name, text) in CASES {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let executor = Executor::default().with_tier(Jit::from(threshold));
            let context = isolate.create_context(&Builtins);
            let done = executor.eval(&mut isolate, &context, &Source { text, file: "context.js" });
            assert!(done.is_ok(), "{name}, compiled after {threshold}: {:?}", done.err());
        }
    }
}
