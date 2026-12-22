use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{ContextBrand, CreateParams, Isolate, ScopeGlobal, Source};
use j8platform::DefaultPlatform;

const FUNCTIONS: usize = 200;

const MAKE: &str = "globalThis.keep = []; for (let i = 0; i < 200; i++) keep.push(eval('(function (x) { return { a: x, b: ' + i + ' }; })'));";

const CALL: &str = "(() => { let s = 0; for (let i = 0; i < 200; i++) { const o = keep[i](i); s += o.a + o.b; } return s; })()";

const SUM: f64 = 39_800.0;

fn number<'p>(isolate: &mut Isolate<'p>, executor: &Executor<'p>, cx: &ScopeGlobal<'p, ContextBrand>, text: &str) -> f64 {
    let g = executor.eval(isolate, cx, &Source { text, file: "code_gc.js" }).expect("runs");
    isolate.enter(cx, executor, |a| a.local(&g).as_number().expect("a number"))
}

fn moves_and_frees_code(_tiered: bool) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &cx, &Source { text: MAKE, file: "code_gc.js" }).expect("runs");
    let made = executor.live_functions();
    assert!(made >= FUNCTIONS, "{made} live functions after making {FUNCTIONS}");
    for _ in 0..3 {
        assert_eq!(number(&mut isolate, &executor, &cx, CALL), SUM);
        isolate.collect();
    }
    assert_eq!(number(&mut isolate, &executor, &cx, CALL), SUM);
    executor.eval(&mut isolate, &cx, &Source { text: "keep = null;", file: "code_gc.js" }).expect("runs");
    isolate.collect();
    let left = executor.live_functions();
    assert!(left + FUNCTIONS <= made, "{left} of {made} functions still live after dropping {FUNCTIONS}");
}

#[test]
fn interpreted_code_moves_and_dies() {
    moves_and_frees_code(false);
}

#[test]
fn compiled_code_moves_and_dies() {
    moves_and_frees_code(true);
}

/// Code counts in the use of the heap while a function of it is live, with its text, and no longer.
#[test]
fn code_counts_in_the_heap_until_it_dies() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let mut run = |text: &str| {
        executor.eval(&mut isolate, &cx, &Source { text, file: "code_gc.js" }).expect("runs");
        isolate.collect();
        isolate.heap_used()
    };
    run("globalThis.keep = [];");
    let before = run("keep.length = 0;");
    // As many functions with the same code, but for the text of each: a comment of 1000 letters
    let short = run("for (let i = 0; i < 200; i++) keep.push(new Function('return ' + i));");
    let dropped = run("keep.length = 0;");
    let long = run("for (let i = 0; i < 200; i++) keep.push(new Function('return ' + i + '/*' + 'a'.repeat(1000) + '*/'));");
    assert!(short > before, "{short} after {before}");
    assert!(dropped < before + (short - before) / 4, "dropped functions give back what they took: {dropped}, {short} before, {before} at first");
    assert!(long >= short + 200 * 1000 && long < short + 200 * 1200, "{long} with a text of 1000 letters more than {short}");
    // And its instructions: eight bytes and more each
    run("keep.length = 0;");
    let many = run("for (let i = 0; i < 200; i++) keep.push(new Function('a', 'return ' + 'a+'.repeat(500) + i));");
    assert!(many > short + 200 * 4000, "{many} with 500 additions each, {short} without");
}
