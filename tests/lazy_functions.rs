//! A function is compiled when it is first called: until then nothing of it is there, and afterwards nobody can tell.

use std::sync::Arc;

use j8builtins::Builtins;
use j8executor::{CodeCache, Executor};
use j8framework::{CreateParams, Isolate, Quota, ScriptKind, Source};
use j8platform::DefaultPlatform;

/// Makes a function long enough to be put off.
const PAD: &str = "/* a comment long enough for the function around it to be worth putting off until it is called */";

/// The threshold of the JIT.
const TIERS: [Option<u32>; 3] = [None, Some(0), Some(64)];

/// `text` with the padding for `~`, and so much after it that no function is the larger part, which is not put off.
fn padded(text: &str) -> String {
    let text = text.replace('~', PAD);
    let after = PAD.repeat(text.len() / PAD.len() + 1);
    text + &after
}

/// The completion value of `text`, in which `~` stands for the padding, or what it threw.
fn run(tier: Option<u32>, text: &str) -> String {
    let platform = DefaultPlatform::default();
    let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(j8jit::Jit::from(n)));
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text: &padded(text), file: "lazy.js" });
    isolate.enter(&cx, &executor, |a| {
        let v = match &r {
            Ok(v) => a.local(v),
            Err(j8framework::Error::Exception) => a.take_exception(),
            Err(e) => return format!("{e}"),
        };
        a.to_string(v).map_or_default(|s| String::from(&**s))
    })
}

fn check(cases: &[(&str, &str)]) {
    for (text, want) in cases {
        for tier in TIERS {
            assert_eq!(run(tier, text), *want, "JIT: {tier:?}, {text}");
        }
    }
}

/// How many functions are loaded after `text`, of which no function is the larger part.
fn loaded(text: &str) -> usize {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &cx, &Source { text: &padded(text), file: "lazy.js" }).expect("runs");
    executor.live_functions()
}

#[test]
fn what_is_in_a_function_is_not_there_before_it_is_called() {
    let f = "function f() { ~ return [() => 1, () => 2, function () { return () => 3 }] }";
    // The script and the function
    assert_eq!(loaded(f), 2);
    assert_eq!(loaded(&format!("{f} f.length + f.name")), 2);
    assert_eq!(loaded(&format!("{f} f()")), 6);
    assert_eq!(loaded(&format!("{f} f(); f()")), 6, "it is compiled once");
    assert_eq!(loaded(&format!("{f} function g() {{ ~ return f() }} 1")), 3);
    assert_eq!(loaded(&format!("{f} function g() {{ ~ return f() }} g()")), 7);
    // Not those that are short, called where they are written, or beside an eval
    assert_eq!(loaded("function f() { return () => 1 }"), 3);
    assert_eq!(loaded("var x = 1; (function () { ~ return function g() { ~ return () => 1 } })()"), 3);
    assert_eq!(loaded("function f() { ~ return () => 1 } eval('1')"), 4);
}

#[test]
fn it_sees_the_variables_around_it() {
    check(&[
        ("let a = 1; const b = 2; var c = 3; function f() { ~ a++; c++; return [a, b, c].join() } f() + ' ' + f()", "2,2,4 3,2,5"),
        ("function o(p) { ~ let q = p * 2; { let q = 5; var r = function () { ~ q++; return function () { ~ return [p, q].join() } } } return [r()(), r()(), q].join(' ') } o(1)", "1,6 1,7 2"),
        ("let fs = []; for (let i = 0; i < 3; i++) fs.push(function () { ~ return i++ }); fs.map(f => f() + f()).join()", "1,3,5"),
        ("function f() { ~ return v } let r; try { f() } catch (e) { r = e.name + ': ' + e.message } let v = 1; r + f()", "ReferenceError: Cannot access 'v' before initialization1"),
        ("(function () { ~ function f() { ~ return v } let r; try { f() } catch (e) { r = e.name } let v = 1; return r + f() })()", "ReferenceError1"),
        ("(function () { const c = 1; function f() { ~ c = 2 } try { f() } catch (e) { return e.name + c } })()", "TypeError1"),
        ("var o = { x: 1 }, x = 2; with (o) { var f = function () { ~ return x } } o.x = 3; let r = f(); delete o.x; r + ',' + f()", "3,2"),
        ("(function () { switch (1) { case 0: let s; case 1: var f = function () { ~ return s } } try { return f() } catch (e) { return e.name } })()", "ReferenceError"),
        ("function f() { ~ return typeof nothing + typeof undefined + (() => this === globalThis)() } f()", "undefinedundefinedtrue"),
        ("try { throw 7 } catch (e) { var f = function () { ~ return e } } f()", "7"),
    ]);
}

#[test]
fn a_function_at_the_very_start_has_a_this_of_its_own() {
    check(&[
        ("function f() { return (() => this.x)() } f.call({ x: 1 })", "1"),
        ("function f() { ~ return (() => this.x)() } f.call({ x: 1 })", "1"),
        ("class C { static x = (() => this.name)() } C.x", "C"),
        ("(() => this === globalThis)()", "true"),
    ]);
}

#[test]
fn a_named_function_is_bound_to_its_name() {
    check(&[
        ("var f = function g(n) { ~ return n ? g(n - 1) : typeof g }; f(3)", "function"),
        ("var f = function g() { ~ g = 1; return typeof g }; f()", "function"),
        ("var f = function g() { 'use strict'; ~ g = 1 }; try { f() } catch (e) { e.name }", "TypeError"),
        ("var f = function g() { ~ return function () { ~ g = 1; return typeof g } }; f()()", "function"),
        ("var f = function g() { ~ return function () { 'use strict'; ~ g = 1 } }; try { f()() } catch (e) { e.name }", "TypeError"),
        ("function f() { ~ return f } var g = f; f = 1; g()", "1"),
        ("function* yield() { ~ return 1 } async function await() { ~ } yield().next().value + typeof await()", "1object"),
    ]);
}

#[test]
fn it_is_like_any_other_function() {
    check(&[
        ("function f(a, b = 1, c) { ~ return 1 } [f.length, f.name, 'prototype' in f, f.toString() === 'function f(a, b = 1, c) { ~ return 1 }'].join()", "1,f,true,true"),
        ("var f = function () { ~ }; f.name + f.toString().length", &format!("f{}", "function () {  }".len() + PAD.len())),
        ("function f(a) { ~ arguments[0] = 2; return a + arguments.length } f(1, 5, 6)", "5"),
        ("'use strict'; function f(a) { ~ arguments[0] = 2; return a + String(this) } f(1)", "1undefined"),
        ("function f({ a, b: [c] }, ...d) { ~ return [a, c, d].join() } f({ a: 1, b: [2] }, 3, 4)", "1,2,3,4"),
        ("function F(x) { ~ this.x = x; this.t = new.target === F } F.prototype.g = function () { ~ return this.x }; let o = new F(4); o.g() + String(o.t)", "4true"),
        ("function F() { ~ this.x = 1 } class G extends F { constructor() { super(); this.y = 2 } } let g = new G(); g.x + g.y", "3"),
        ("function* f(n) { ~ for (let i = 0; i < n; i++) yield i } [...f(3)].join()", "0,1,2"),
        ("[3, 1, 2].sort(function (a, b) { ~ return a - b }).map(function (x) { ~ return x * 2 }).join()", "2,4,6"),
        ("function f() { ~ return this.a + arguments[0] } f.call({ a: 1 }, 2) + f.apply({ a: 3 }, [4]) + f.bind({ a: 5 }, 6)()", "21"),
        ("function f() { ~ class C { #p = 1; m() { return function (o) { ~ return o.#p } } } return new C().m()(new C()) } f()", "1"),
        ("function f(n) { ~ let s = 0; for (let i = 0; i < n; i++) s += g(i); return s } function g(x) { ~ return x & 7 } f(20000)", "70000"),
        ("let log = []; function f(n) { ~ using a = { [Symbol.dispose]() { log.push(n) } }; { using b = { [Symbol.dispose]() { log.push('b') } } } return log.push('r') } f(1); f(2); log.join()", "b,r,1,b,r,2"),
        ("function f() { ~ return /a(b+)/.exec('xabbb')[1] + `${1 + 1}` + ((x) => String.raw(x))`\\n` } f()", "bbb2\\n"),
    ]);
}

#[test]
fn its_errors_say_where_they_are() {
    let cases = [
        ("\n\nfunction f() { ~\n  null.x }\ntry { f() } catch (e) { e.stack.match(/lazy.js:\\d+:\\d+/g).join() }", "lazy.js:4:8,lazy.js:5:7"),
        ("function f() { ~\n return function () { ~\n\n   throw new Error('é') } }\ntry { f()() } catch (e) { e.stack.match(/lazy.js:\\d+:\\d+/g)[0] }", "lazy.js:4:10"),
        ("'é'; function f() { ~\n 'é'; null.x }\ntry { f() } catch (e) { e.stack.match(/lazy.js:\\d+:\\d+/g)[0] }", "lazy.js:2:12"),
    ];
    for (text, want) in cases {
        assert_eq!(run(None, text), want, "{text}");
    }
}

#[test]
fn a_function_that_is_never_called_is_checked() {
    for bad in ["let x; let x", "return = 1", "break", "'use strict'; with (a) {}", "/(/", "for (;;", "new.target = 1", "await 1; yield 2 3"] {
        for tier in TIERS {
            let got = run(tier, &format!("function f() {{ ~ {bad} }} 'loaded'"));
            assert_ne!(got, "loaded", "JIT: {tier:?}, {bad}");
        }
    }
}

#[test]
fn a_function_that_is_too_large_throws_when_it_is_called() {
    let many = (0..70_000).map(|i| format!("s += {i}.5; ")).collect::<Vec<_>>().concat();
    let text = format!("function f() {{ let s = 0; {many} return s }} var r = 'loaded'; try {{ f() }} catch (e) {{ r += e.name }} r");
    let got = run(None, &text);
    assert_eq!(got, "loadedSyntaxError");
    assert_eq!(run(None, &format!("function f() {{ let s = 0; {many} return s }} 'never called'")), "never called");
}

#[test]
fn isolates_that_share_a_cache_share_what_is_compiled() {
    let cache: Arc<CodeCache> = CodeCache::shared();
    let platform = DefaultPlatform::default();
    let text = padded("let n = 0; function f() { ~ return function g() { ~ return ++n } } var h = f(); h(); h() + f()()");
    for _ in 0..3 {
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let executor = Executor::default().with_cache(Arc::clone(&cache));
        let cx = isolate.create_context(&Builtins);
        let mut job = executor.start(&Source { text: &text, file: "shared.js" }, ScriptKind::Shared).expect("compiles");
        let v = loop {
            if let Some(v) = executor.resume(&mut isolate, &cx, &mut job, &mut Quota::from(1000)).expect("runs") {
                break v;
            }
        };
        let got = isolate.enter(&cx, &executor, |a| a.local(&v).as_number());
        assert_eq!(got, Some(5.0));
    }
}

#[test]
fn it_survives_collections() {
    let text = "let keep = []; function f(i) { ~ return function (x) { ~ return () => [i, x] } } for (let i = 0; i < 300; i++) { let g = f(i); if (i % 50 === 0) keep.push(g); new Array(5000).fill({}) } keep.map(g => g(1)().join('')).join()";
    check(&[(text, "01,501,1001,1501,2001,2501")]);
}
