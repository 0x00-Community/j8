use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, FuncId, Isolate, Source};
use j8ir::Kind;
use j8platform::DefaultPlatform;

use super::Jit;

const SCRIPT: &str = "function sum(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }
function twice(x) { return x + x; }
let t = 0; for (let i = 0; i < 400; i++) { t += sum(i & 15) + twice(i) * 0.5; } String(t)";

/// What the script gives where building the graphs of `broken` panics, and the graphs that were to be built.
fn run(mut jit: Jit, broken: Option<FuncId>) -> (String, Vec<(FuncId, Kind)>) {
    let built = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&built);
    jit.building = Some(Box::new(move |f, kind| {
        seen.borrow_mut().push((f, kind));
        assert_ne!(Some(f), broken, "the compiler panics");
    }));
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default().with_tier(jit);
    let context = isolate.create_context(&Builtins);
    let got = executor.eval(&mut isolate, &context, &Source { text: SCRIPT, file: "script.js" }).unwrap_or_else(|e| panic!("{e:?}"));
    let got = isolate.enter(&context, &executor, |a| {
        let got = a.local(&got);
        String::from(&**a.to_string(got).expect("a string"))
    });
    (got, built.take())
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
