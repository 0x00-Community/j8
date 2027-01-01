use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, FuncId, Isolate, Source};
use j8platform::DefaultPlatform;

use super::{Jit, Loop};
use crate::shared::Kind;

const SCRIPT: &str = "function sum(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }
function twice(x) { return x + x; }
let t = 0; for (let i = 0; i < 400; i++) { t += sum(i & 15) + twice(i) * 0.5; } String(t)";

/// What the script gives where building the graphs of `broken` panics, and the graphs that were to be built.
fn run(jit: Jit, broken: Option<FuncId>) -> (String, Vec<(FuncId, Kind)>) {
    let (got, built, _) = run_script(jit, SCRIPT, CreateParams::default(), broken);
    (got, built)
}

/// As [`run`], of `script`, and how often it was collected.
fn run_script(mut jit: Jit, script: &str, params: CreateParams, broken: Option<FuncId>) -> (String, Vec<(FuncId, Kind)>, u64) {
    let built = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&built);
    jit.building = Some(Box::new(move |f, kind| {
        seen.borrow_mut().push((f, kind));
        assert_ne!(Some(f), broken, "the compiler panics");
    }));
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, params);
    let executor = Executor::default().with_tier(jit);
    let context = isolate.create_context(&Builtins);
    let got = executor.eval(&mut isolate, &context, &Source { text: script, file: "script.js" }).unwrap_or_else(|e| panic!("{e:?}"));
    let got = isolate.enter(&context, &executor, |a| {
        let got = a.local(&got);
        String::from(&**a.to_string(got).expect("a string"))
    });
    (got, built.take(), isolate.gc_cycles())
}

/// Machine code leaves for each collection in what it calls. That says nothing of what it guessed: it is entered again, and not compiled anew.
#[test]
fn collections_give_no_code_up() {
    let script = |rounds: u32| {
        format!(
            "const churn = (n) => {{ let t; for (let i = 0; i < n; i++) t = [i, {{ i }}]; return t[0]; }};
             const f = (i, n) => {{ const o = {{ i }}; Reflect.apply(churn, null, [n]); return o.i; }};
             let s = 0; for (let i = 0; i < 300; i++) s += f(i, 300); for (let i = 0; i < {rounds}; i++) s += f(i, 3000); String(s)"
        )
    };
    let ran = |rounds| run_script(Jit::from(20), &script(rounds), CreateParams { collect_threshold: NonZeroUsize::new(64 << 10), ..CreateParams::default() }, None);
    let (few, many) = (ran(30), ran(600));
    assert_eq!(many.0, (299 * 150 + 599 * 300).to_string());
    assert!(many.2 > few.2 + 300, "{} collections, then {}", few.2, many.2);
    assert_eq!(many.1, few.1, "the same is compiled");
}

#[test]
fn a_function_the_compiler_panics_on_stays_with_the_interpreter() {
    for threshold in [0, 50] {
        let (got, all) = run(Jit::from(threshold), None);
        assert!(got.parse::<f64>().is_ok_and(|t| t > 0.0), "{got}");
        let mut functions: Vec<FuncId> = all.iter().map(|(f, _)| *f).collect();
        functions.sort_by_key(|f| f.0);
        functions.dedup();
        assert!(functions.len() >= 2, "compiled at {threshold}: {all:?}");
        for broken in functions {
            let (survived, tried) = run(Jit::from(threshold), Some(broken));
            assert_eq!(survived, got, "{broken:?} at {threshold}");
            for (i, (f, kind)) in tried.iter().enumerate() {
                assert!(*f != broken || !tried[..i].contains(&(*f, *kind)), "{broken:?} was tried again: {tried:?}");
            }
            assert!(tried.iter().any(|(f, _)| *f != broken) || threshold == 0, "the others are compiled: {tried:?}");
        }
    }
}

#[test]
fn after_a_panic_in_the_back_end_the_same_thread_compiles_the_next() {
    let jit = Jit::from(0);
    for i in 0..8 {
        let super::Work::Done(made) = jit.work(move |_| if i % 2 == 0 { panic!("the back end panics") } else { i }) else { unreachable!("nothing is in the background") };
        assert_eq!(made, (i % 2 == 1).then_some(i));
    }
}

/// Which of `entries` go into machine code, where each would run so many steps.
fn entered(l: &mut Loop, entries: impl IntoIterator<Item = u64>) -> Vec<bool> {
    let enter = |steps| {
        let enters = !l.declines();
        if enters {
            l.ran(steps);
        }
        enters
    };
    entries.into_iter().map(enter).collect()
}

#[test]
fn a_loop_that_goes_round_a_few_times_is_left_to_the_interpreter() {
    let short = entered(&mut Loop::default(), core::iter::repeat_n(4, 10_000));
    assert!(short[..20].iter().all(|&e| e), "not before it is known to be short");
    assert!(short.iter().filter(|&&e| e).count() < 1_000, "{} of 10000 entries", short.iter().filter(|&&e| e).count());

    // Not worth it on average, though it is now and then
    let seldom = entered(&mut Loop::default(), (0..10_000).map(|i| if i % 100 == 0 { 1_000 } else { 0 }));
    assert!(seldom.iter().filter(|&&e| e).count() < 2_000, "{} of 10000 entries", seldom.iter().filter(|&&e| e).count());
}

#[test]
fn a_loop_that_is_worth_it_stays_in_machine_code() {
    type Steps = fn(u64) -> u64;
    let cases: [(&str, Steps); 4] = [
        ("always long", |_| 1_000),
        ("just long enough", |_| Loop::ENTRY),
        ("long every tenth time", |i| if i % 10 == 9 { 10_000 } else { 2 }),
        ("short at first, but not for as long as it takes to tell", |i| if i < 20 { 2 } else { 200 }),
    ];
    for (name, steps) in cases {
        assert!(entered(&mut Loop::default(), (0..10_000).map(steps)).iter().all(|&e| e), "{name}");
    }
}

#[test]
fn a_loop_that_becomes_long_comes_back_to_machine_code() {
    let mut l = Loop::default();
    entered(&mut l, core::iter::repeat_n(2, 10_000));
    let long = entered(&mut l, core::iter::repeat_n(500, 10_000));
    let back = long.iter().position(|&e| e).expect("it is tried again");
    assert!(back < 100, "after {back} times");
    assert!(long[back..].iter().all(|&e| e), "and stays");
}
