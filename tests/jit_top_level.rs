//! A hot loop at the top level of a script is the JIT's like one in a function.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8builtins::Builtins;
use j8executor::{Entry, Executor, Tier, Tiered};
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

const THRESHOLD: u32 = 10;

/// The JIT, counting the loops it is asked to go on with and those it does.
struct Counting {
    jit: j8jit::Jit,
    asked: Arc<AtomicUsize>,
    ran: Arc<AtomicUsize>,
}

impl Tier for Counting {
    fn threshold(&self) -> u32 {
        THRESHOLD
    }

    fn enter(&self, _: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        Tiered::Interpret
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let r = self.jit.osr(e, at);
        if matches!(r, Tiered::Resumed) {
            self.ran.fetch_add(1, Ordering::Relaxed);
        }
        r
    }
}

/// What `text` gives, and how many loops the JIT was asked to go on with and did.
fn run(text: &str) -> (String, usize, usize) {
    let (asked, ran) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let tier = Counting { jit: j8jit::Jit::from(THRESHOLD), asked: Arc::clone(&asked), ran: Arc::clone(&ran) };
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default().with_tier(tier);
    let context = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &context, &Source { text, file: "main.js" }).expect("the script runs");
    let got = isolate.enter(&context, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("a primitive"))
    });
    (got, asked.load(Ordering::Relaxed), ran.load(Ordering::Relaxed))
}

#[test]
fn a_hot_top_level_loop_runs_compiled() {
    let (got, _, ran) = run("let s = 0; for (let i = 0; i < 100000; i++) s += i & 7; s");
    assert_eq!(got, "350000");
    assert!(ran > 0, "the loop went on in machine code");
}

#[test]
fn a_loop_below_the_threshold_stays_interpreted() {
    let (got, asked, _) = run("var s = 0; for (var i = 0; i < 5; i++) s += i; s");
    assert_eq!((got.as_str(), asked), ("10", 0));
}

/// Assigning a global is not compiled, so machine code leaves in the first round every time.
#[test]
fn a_loop_that_never_gets_round_in_machine_code_is_given_up() {
    let (got, _, ran) = run("var s = 0; for (var i = 0; i < 20000; i++) s += i & 7; s");
    assert_eq!(got, "70000");
    assert!(ran < 100, "machine code was entered {ran} times for nothing");
}

/// Leaving at the loop's end is no reason to give it up. (The calls are not in a loop, which would take the function in.)
#[test]
fn a_loop_that_ends_often_stays_compiled() {
    let calls = "t += f(80);".repeat(100);
    let (got, _, ran) = run(&format!("function f(n) {{ let s = 0; for (let i = 0; i < n; i++) s += i & 7; return s; }} let t = 0; {calls} t"));
    assert_eq!(got, "28000");
    assert!(ran >= 90, "only {ran} of 100 loops ran in machine code");
}

/// Calls of `f`, too large to be built into the loop, whose result is `result` of an integer.
fn calls(result: &str) -> (String, usize, usize) {
    let work = "x = (x * 3 + 1) & 1023;".repeat(40);
    run(&format!("function f(x) {{ {work} return {result}; }} let n = 0; for (let i = 0; i < 20000; i++) {{ const r = f(i); n += typeof r === 'object' ? r.x : r; }} n"))
}

/// Compiled code takes a call's result for an integer until it sees another: guessed wrong each time, the loop would be given up and stay interpreted.
#[test]
fn a_loop_whose_calls_return_objects_stays_compiled() {
    let (got, asked, ran) = calls("{ x }");
    assert_eq!(got, calls("x").0);
    assert!(asked - ran < 10, "{asked} rounds asked for machine code, {ran} ran it");
}

#[test]
fn a_loop_whose_calls_return_integers_stays_compiled() {
    let (_, asked, ran) = calls("x");
    assert!(ran > 0 && asked - ran < 10, "{asked} rounds asked for machine code, {ran} ran it");
}

/// A comparison with a number, of values that are none: guessed to be numbers each time, the loop would be given up as well.
#[test]
fn a_loop_that_compares_other_values_with_numbers_stays_compiled() {
    let compare = |values: &str| run(&format!("const v = [{values}]; let n = 0; for (let i = 0; i < 20000; i++) {{ if (v[i & 3] === 0) n++; if (v[i & 3] !== 1) n += 2; }} n"));
    for (values, want) in [("'0', {}, null, 0n", "40000"), ("0, 1, 2, 3", "35000"), ("0, 1.5, NaN, 'x'", "45000")] {
        let (got, asked, ran) = compare(values);
        assert_eq!(got, want, "{values}");
        assert!(asked - ran < 10, "{values}: {asked} rounds asked for machine code, {ran} ran it");
    }
}

/// Code that starts with something that is not compiled is left at once; its loops are compiled all the same.
#[test]
fn a_loop_after_what_is_not_compiled_stays_compiled() {
    for (first, want) in [("const a = [1, 2, 3, 4];", "100000"), ("const a = [...'1234'].map(Number);", "100000"), ("class A { static #a = 1; } const a = [1, 2, 3, 4];", "100000")] {
        let (got, asked, ran) = run(&format!("function f() {{ {first} let s = 0; for (let i = 0; i < 2000; i++) s += a[i & 3]; return s; }} let r = 0; for (let k = 0; k < 20; k++) r += f(); r"));
        assert_eq!(got, want, "{first}");
        assert!(ran > 0 && asked - ran < 400, "{first}: of 40000 rounds {asked} rounds asked for machine code, {ran} ran it");
    }
}

/// What is not compiled in one loop, or is guessed wrong there again and again, is nothing to the loops next to it.
#[test]
fn a_loop_is_given_up_alone() {
    let given_up = "for (let i = 0; i < 3000; i++) { delete o[i]; n++; }";
    let compiled = "for (let i = 0; i < 3000; i++) n += i & 1;";
    let loops = |body: &str| run(&format!("function f(o) {{ let n = 0; {body} return n; }} f({{}})"));
    let (got, asked, ran) = loops(given_up);
    assert_eq!(got, "3000");
    assert!(ran < asked && ran < 50, "delete is compiled now, so this tests nothing: {asked} asked, {ran} ran");
    let (got, asked_both, ran_both) = loops(&format!("{given_up} {compiled} {given_up} {compiled}"));
    assert_eq!(got, "9000");
    assert!(ran_both > 2 * ran, "{asked_both} rounds asked for machine code, {ran_both} ran it, {ran} of them in each loop that is given up");
    assert!(asked < 1000, "a loop that is given up asked {asked} times in 3000 rounds");
}
