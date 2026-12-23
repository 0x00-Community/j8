//! The name of a bound function is made when it is read: no script can tell, but for the memory.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

fn eval(text: &str) -> String {
    eval_and_weigh(text).0
}

/// What `text` gives, and how many bytes the heap holds after it.
fn eval_and_weigh(text: &str) -> (String, usize) {
    let platform = DefaultPlatform::default();
    let (executor, mut isolate) = (Executor::default(), Isolate::new(&platform, CreateParams::default()));
    let context = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &context, &Source { text, file: "bound.js" }).expect("the script runs");
    isolate.enter(&context, &executor, |a| {
        let v = a.local(&r);
        (String::from(&**a.to_string(v).expect("a primitive")), a.heap_used())
    })
}

#[test]
fn bound_functions_have_the_names_of_the_specification() {
    for (text, want) in [
        ("(function f() {}).bind().name", "bound f"),
        ("(function f() {}).bind().bind().bind().name", "bound bound bound f"),
        ("(() => {}).bind().name", "bound "),
        ("const b = (function f() {}).bind(); b.name; b.bind().name", "bound bound f"),
        ("const b = (function f() {}).bind(), c = b.bind(); b.name + ',' + c.name", "bound f,bound bound f"),
        ("(function 名() {}).bind().bind().name", "bound bound 名"),
        ("const d = Object.getOwnPropertyDescriptor((function f() {}).bind(), 'name'); [d.value, d.writable, d.enumerable, d.configurable].join()", "bound f,false,false,true"),
    ] {
        assert_eq!(eval(text), want, "{text}");
    }
}

/// The name is the target's when it is bound, not when it is read.
#[test]
fn what_happens_to_the_target_changes_no_name() {
    for (text, want) in [
        ("function f() {} const b = f.bind(); Object.defineProperty(f, 'name', { value: 'g' }); b.name", "bound f"),
        ("function f() {} const b = f.bind(), c = b.bind(); Object.defineProperty(b, 'name', { value: 'g' }); c.name + ',' + b.bind().name", "bound bound f,bound g"),
        ("function f() {} const b = f.bind(); delete b.name; b.bind().name", "bound "),
        ("function f() {} const b = f.bind(); Object.defineProperty(b, 'name', { value: 7 }); b.bind().name", "bound "),
        ("let n = 0; function f() {} Object.defineProperty(f, 'name', { get() { n++; return 'x' } }); const b = f.bind(); n + b.name + b.name + n", "1bound xbound x1"),
    ] {
        assert_eq!(eval(text), want, "{text}");
    }
}

/// With every name made at once these would hold 2.7 GB and 120 GB.
#[test]
fn binding_over_and_over_takes_memory_in_proportion() {
    let (got, held) = eval_and_weigh("var f = function g() {}; for (let i = 0; i < 3e4; i++) f = f.bind(); f.name.length + ',' + f.name.endsWith(' bound g')");
    assert_eq!(got, "180001,true");
    assert!(held < 64 << 20, "{held} bytes");
    let (got, held) = eval_and_weigh("var f = () => 1; for (let i = 0; i < 2e5; i++) f = f.bind(); f()");
    assert_eq!(got, "1");
    assert!(held < 256 << 20, "{held} bytes");
}
