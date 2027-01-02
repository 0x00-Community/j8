use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{ContextBrand, CreateParams, Isolate, ScopeGlobal, Source};
use j8platform::DefaultPlatform;

const FUNCTIONS: usize = 3000;

const MAKE: &str = "globalThis.keep = []; for (let i = 0; i < 3000; i++) keep.push(new Function(\"return 'constant number \" + i + \" of many';\"));";

const CHECK: &str = "(() => { let bad = 0; for (let i = 0; i < 3000; i++) if (keep[i]() !== 'constant number ' + i + ' of many') bad++; return bad; })()";

const CALLS: &str = "(() => { let n = 0; for (let round = 0; round < 20; round++) for (let i = 0; i < 3000; i++) n += keep[i]().length; return n; })()";

fn number<'p>(isolate: &mut Isolate<'p>, executor: &Executor<'p>, cx: &ScopeGlobal<'p, ContextBrand>, text: &str) -> f64 {
    let g = executor.eval(isolate, cx, &Source { text, file: "string_constants.js" }).expect("runs");
    isolate.enter(cx, executor, |a| a.local(&g).as_number().expect("a number"))
}

/// Past any number of functions, a string constant keeps its text through collections that move it.
#[test]
fn string_constants_of_many_functions_survive_collections() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &cx, &Source { text: MAKE, file: "string_constants.js" }).expect("runs");
    for _ in 0..3 {
        assert_eq!(number(&mut isolate, &executor, &cx, CHECK), 0.0);
        isolate.collect();
    }
    assert_eq!(number(&mut isolate, &executor, &cx, CHECK), 0.0);
}

/// A string constant is made once: loading it again takes nothing from the heap, however many functions there are.
#[test]
fn loading_a_string_constant_again_allocates_nothing() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &cx, &Source { text: MAKE, file: "string_constants.js" }).expect("runs");
    assert_eq!(number(&mut isolate, &executor, &cx, CHECK), 0.0);
    isolate.collect();
    let before = isolate.heap_used();
    let total = number(&mut isolate, &executor, &cx, CALLS);
    let after = isolate.heap_used();
    assert!(total > 0.0);
    let grown = after.saturating_sub(before);
    assert!(grown < FUNCTIONS * 16, "{grown} bytes for loading {FUNCTIONS} string constants 20 times more");
}

/// The strings of a function's constants die with its code.
#[test]
fn string_constants_die_with_their_functions() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let mut run = |text: &str| {
        executor.eval(&mut isolate, &cx, &Source { text, file: "string_constants.js" }).expect("runs");
        isolate.collect();
        isolate.heap_used()
    };
    let start = run("globalThis.keep = [];");
    let made = run(&format!("{MAKE} {CHECK};"));
    let dropped = run("keep = null;");
    assert!(made > start, "{made} after {start}");
    assert!(dropped < start + (made - start) / 4, "dropped functions give back their strings: {dropped}, {made} before, {start} at first");
}
