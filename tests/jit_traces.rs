//! The stacks and the wording of errors are the same whether the code is interpreted or compiled; what is expected is what V8 gives.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

fn eval(text: &str, threshold: Option<u32>) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let mut executor = Executor::default();
    if let Some(threshold) = threshold {
        executor = executor.with_tier(Jit::from(threshold));
    }
    let context = isolate.create_context(&Builtins);
    let result = executor.eval(&mut isolate, &context, &Source { text, file: "a.js" }).expect("the script runs");
    isolate.enter(&context, &executor, |a| {
        let v = a.local(&result);
        String::from(&**a.to_string(v).expect("a string"))
    })
}

fn as_in_v8(text: &str, want: &str, thresholds: &[Option<u32>]) {
    for &threshold in thresholds {
        let got = eval(text, threshold);
        let bad: Vec<_> = got.lines().zip(want.lines()).filter(|(got, want)| got != want).collect();
        assert!(bad.is_empty(), "{threshold:?}: {bad:#?}");
        assert_eq!(got.lines().count(), want.lines().count(), "{threshold:?}");
    }
}

#[test]
fn errors_of_code_that_runs_often_have_the_stacks_of_v8() {
    as_in_v8(include_str!("traces.js"), include_str!("traces.expected"), &[None, Some(0), Some(1), Some(7), Some(50)]);
}

#[test]
fn machine_code_places_and_words_errors_as_the_interpreter() {
    as_in_v8(include_str!("positions.js"), include_str!("positions.expected"), &[Some(0), Some(1)]);
    as_in_v8(include_str!("private_names.js"), include_str!("private_names.expected"), &[Some(0), Some(1)]);
}
