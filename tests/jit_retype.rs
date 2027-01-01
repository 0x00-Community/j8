//! How often a function is compiled whose values change their types long after its instructions stopped to record them. The log of the tier tells,
//! so each case runs in a process of its own.

use std::process::Command;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const CASE: &str = "J8_RETYPE_CASE";
const ROUND: &str = "-- round";

/// `f` reads four properties, whose types nothing but its own instructions know.
const F: &str = "const f = o => o.x * 2 + o.y * 3 + o.z * 5 + o.w * 7;
const mk = h => ({ x: 1 + h, y: 2 + h, z: 3 + h, w: 4 + h });
const ints = mk(0), floats = mk(0.5), texts = { x: '1', y: '2', z: '3', w: '4' };
function same(a, b) { for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false; return true; }
function check(ok) { if (ok !== true) throw new Error('wrong'); }
function checks(a) { check(same(a, a)); check(same([1], [1])); check(same([a], [a])); check(same(a, [1, 2])); check(same([2], [2])); return 1; }
const sum = n => { let s = 0; for (let i = 0; i < n; i++) s += checks([1, 2]); return s; };
const run = (o, n) => { let s = 0; for (let i = 0; i < n; i++) s += f(o); return s; };";

/// Runs `rounds` one after another; for each how often something was compiled, and how often machine code left for a wrong guess.
fn counts(test: &str, rounds: &[(&str, &str)]) -> Vec<(usize, usize)> {
    if std::env::var_os(CASE).is_some() {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        // More than it takes to stop recording
        let executor = Executor::default().with_tier(Jit::from(8000));
        let context = isolate.create_context(&Builtins);
        executor.eval(&mut isolate, &context, &Source { text: F, file: "f.js" }).expect("it is a script");
        for (text, want) in rounds {
            eprintln!("{ROUND}");
            let got = executor.eval(&mut isolate, &context, &Source { text, file: "round.js" }).expect("it is a script");
            isolate.enter(&context, &executor, |a| {
                let got = a.local(&got);
                assert_eq!(&**a.to_string(got).expect("a string"), *want, "{text}");
            });
        }
        std::process::exit(0);
    }
    let me = std::env::current_exe().expect("a path");
    let out = Command::new(me).args(["--exact", test, "--nocapture"]).env(CASE, "1").env("J8_JIT_LOG", "1").output().expect("it runs");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    // Leaving for the host's turn, in a callee's too, or at a loop's end is no guess.
    let count = |round: &str, what: &str| round.lines().filter(|l| l.contains(what) && !["(Poll,", "(Left,", "(Handed,"].iter().any(|why| l.contains(why))).count();
    log.split(ROUND).skip(1).map(|round| (count(round, "j8jit: compile"), count(round, "j8jit: deopt"))).collect()
}

#[test]
fn types_that_change_are_learnt_at_once() {
    let rounds = [("run(ints, 20000)", "1020000"), ("run(floats, 20000)", "1190000"), ("run(floats, 20000)", "1190000")];
    let [_, changed, after] = counts("types_that_change_are_learnt_at_once", &rounds)[..] else { panic!("three rounds") };
    // `f`, the loop it is inlined in, and `run`, each of them once
    assert!(changed.0 <= 3, "compiled {} times", changed.0);
    assert!(changed.1 >= 1, "the guess that was wrong is counted");
    assert_eq!(after.1, 0, "it goes on in machine code");
}

#[test]
fn numbers_that_become_strings_are_learnt_at_once() {
    let rounds = [("run(ints, 20000)", "1020000"), ("run(texts, 20000)", "1020000"), ("run(texts, 20000)", "1020000")];
    let [_, changed, after] = counts("numbers_that_become_strings_are_learnt_at_once", &rounds)[..] else { panic!("three rounds") };
    // `f`, the loop it is inlined in, and `run`, each of them once
    assert!(changed.0 <= 3, "compiled {} times", changed.0);
    assert!(changed.1 >= 1, "the guess that was wrong is counted");
    assert_eq!(after.1, 0, "it goes on in machine code");
}

#[test]
fn types_that_stay_are_compiled_for_once() {
    let rounds = [("run(ints, 20000)", "1020000"), ("run(ints, 20000)", "1020000")];
    let [first, again] = counts("types_that_stay_are_compiled_for_once", &rounds)[..] else { panic!("two rounds") };
    assert!(first.0 >= 1, "it is compiled");
    assert_eq!((first.1, again.1), (0, 0), "no guess is wrong");
}

#[test]
fn what_calls_give_is_not_guessed_without_reason() {
    // Booleans and undefined, and the undefined receiver of `check`, which went through the loop in `same`
    let rounds = [("sum(20000)", "20000"), ("sum(20000)", "20000")];
    let [first, again] = counts("what_calls_give_is_not_guessed_without_reason", &rounds)[..] else { panic!("two rounds") };
    assert!(first.0 >= 1, "it is compiled");
    assert_eq!((first.1, again.1), (0, 0), "no guess is wrong");
}

#[test]
fn closures_that_share_a_context_are_no_wrong_guess() {
    let rounds = [
        // One closure that each round loads anew, then two of one scope
        ("class V { constructor(x) { this.x = x; } add(o) { return new V(this.x + o.x); } } let v = new V(0); const d = new V(1); for (let i = 0; i < 30000; i++) v = v.add(d); v.x", "30000"),
        ("const make = () => { let c = 0; return { inc() { c++; }, get() { return c; } }; }; const o = make(); let t = 0; for (let i = 0; i < 30000; i++) { o.inc(); t = o.get(); } t", "30000"),
        // Two of two scopes
        ("const a = make(), b = make(); for (let i = 0; i < 30000; i++) { a.inc(); b.inc(); } a.get() + b.get()", "60000"),
    ];
    for (i, (compiled, wrong)) in counts("closures_that_share_a_context_are_no_wrong_guess", &rounds).into_iter().enumerate() {
        assert!(compiled >= 1, "round {i} is compiled");
        assert_eq!(wrong, 0, "round {i}");
    }
}

#[test]
fn a_loop_with_one_target_is_no_wrong_guess() {
    let rounds = [
        // A closure of each round of the loop around, one closure, one as a callback, one that calls itself
        ("function make(k) { let c = 0; return x => (c += x * k); } let t = 0; for (let i = 0; i < 300; i++) { const f = make(i & 3); for (let j = 0; j < 200; j++) t = f(j) % 1000; } t", "700"),
        ("const one = make(1); for (let i = 0; i < 30000; i++) t = one(i & 1); t", "15000"),
        ("const a = Array.from({ length: 30000 }, (_, i) => i & 7); let s = 0; a.forEach(x => { s += x; }); s", "105000"),
        ("const fib = n => n < 2 ? n : fib(n - 1) + fib(n - 2); fib(22)", "17711"),
    ];
    for (i, (compiled, wrong)) in counts("a_loop_with_one_target_is_no_wrong_guess", &rounds).into_iter().enumerate() {
        assert!(compiled >= 1, "round {i} is compiled");
        assert_eq!(wrong, 0, "round {i}");
    }
}
