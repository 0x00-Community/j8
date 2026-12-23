//! Machine code passes integers to machine code, and gets them back, in a form of their own: whatever else a script does with an argument or a
//! result sees the number it is.

#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

fn eval(jit: Option<Jit>, text: &str) -> String {
    let platform = DefaultPlatform::default();
    let executor = match jit {
        Some(jit) => Executor::default().with_tier(jit),
        None => Executor::default(),
    };
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let context = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &context, &Source { text, file: "passed.js" }).expect("the script runs");
    isolate.enter(&context, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("a primitive"))
    })
}

/// `callee` is a function `f` that `g` calls with `i` of 0..300; the last results are given.
fn same_when_compiled(what: &str, callee: &str, call: &str, want: &str) {
    // Larger than what is built into its caller, so that it is called
    let rest = "if (globalThis.never) { globalThis.never++; }".repeat(12);
    let text = format!(
        "var seen = []; {callee} function g(i) {{ {rest} return {call}; }} \
         let out; for (let i = 0; i < 300; i++) out = g(i); JSON.stringify(out) + ',' + typeof out + ',' + Object.is(out, -0)"
    )
    .replace("REST", &rest);
    assert_eq!(eval(None, &text), want, "{what}, interpreted");
    assert_eq!(eval(Some(Jit::from(4)), &text), want, "{what}, compiled");
}

#[test]
fn integers_arrive_as_the_numbers_they_are() {
    for (what, callee, call, want) in [
        ("computed with", "function f(x) { REST return x * 2 + 1; }", "f(i) + 1", "600,number,false"),
        ("negative", "function f(x) { REST return x - 1000; }", "f(-i)", "-1299,number,false"),
        ("the largest", "function f(x) { REST return x; }", "f(2147483647 - i + i) + 1", "2147483648,number,false"),
        ("the smallest", "function f(x) { REST return x; }", "f((-2147483648 + i) - i | 0) - 1", "-2147483649,number,false"),
        ("given back as it came", "function f(x) { REST return x; }", "f(i | 0)", "299,number,false"),
        ("kept in an object", "function f(x) { REST return { x }; }", "f(i | 0).x", "299,number,false"),
        ("kept in an array", "function f(x) { REST return [x, x + 1]; }", "f(i | 0)", "[299,300],object,false"),
        ("kept in a closure", "function f(x) { REST return () => x; }", "f(i | 0)()", "299,number,false"),
        ("compared", "function f(x) { REST return x === 299; }", "f(i | 0)", "true,boolean,false"),
        ("asked its type", "function f(x) { REST return typeof x; }", "f(i | 0)", "\"number\",string,false"),
        ("a condition", "function f(x) { REST return x ? 'yes' : 'no'; }", "f(i & 0)", "\"no\",string,false"),
        ("made text", "function f(x) { REST return 'n' + x; }", "f(i | 0)", "\"n299\",string,false"),
        ("a receiver", "function f() { 'use strict'; REST return this + 1; }", "f.call(i | 0)", "300,number,false"),
        ("a builtin's argument", "function f(x) { REST return Math.max(x, 7); }", "f(i | 0)", "299,number,false"),
        ("one of several ways", "function f(x) { REST let y = x; if (x & 1) y = 'odd'; return y; }", "f(i | 0)", "\"odd\",string,false"),
        ("changed in a loop", "function f(x) { REST for (let k = 0; k < 3; k++) x += k; return x; }", "f(i | 0)", "302,number,false"),
        ("passed on", "function h(x) { REST return x; } function f(x) { REST return h(x); }", "f(i | 0)", "299,number,false"),
        ("a result kept", "function f(x) { REST return x | 0; }", "seen[0] = f(i), seen[0]", "299,number,false"),
    ] {
        same_when_compiled(what, callee, call, want);
    }
}

/// What is no integer is not taken for one.
#[test]
fn what_is_no_integer_stays_what_it_is() {
    for (what, callee, call, want) in [
        ("a negative zero", "function f(x) { REST return x; }", "f(i < 200 ? i : -0)", "0,number,true"),
        ("a negative zero as the result", "function f(x) { REST return x < 200 ? x : -0; }", "f(i)", "0,number,true"),
        ("a fraction after integers", "function f(x) { REST return x + 1; }", "f(i < 200 ? i : 0.5)", "1.5,number,false"),
        ("too large for 32 bits", "function f(x) { REST return x + 1; }", "f(i < 200 ? i : 4294967296)", "4294967297,number,false"),
        ("not a number", "function f(x) { REST return x + 1; }", "String(f(i < 200 ? i : NaN))", "\"NaN\",string,false"),
        ("text after integers", "function f(x) { REST return x + 1; }", "f(i < 200 ? i : 'a')", "\"a1\",string,false"),
        ("nothing after integers", "function f(x) { REST return typeof x; }", "i < 200 ? f(i) : f()", "\"undefined\",string,false"),
        ("an object after integers", "function f(x) { REST return x.y; }", "String(i < 200 ? f(i) : f({ y: 5 }))", "\"5\",string,false"),
        ("null after integers", "function f(x) { REST return x + 1; }", "f(i < 200 ? i : null)", "1,number,false"),
    ] {
        same_when_compiled(what, callee, call, want);
    }
}

/// Machine code that gives up hands its arguments to the interpreter, and a builtin gets what its callback returns.
#[test]
fn the_interpreter_and_builtins_get_numbers() {
    for (what, callee, call, want) in [
        ("given up in the middle", "function f(x, o) { REST const y = x + 1; o.v = y; return [x, y, o.v]; }", "f(i | 0, i < 250 ? { v: 1 } : { a: 1, v: 1 })", "[299,300,300],object,false"),
        ("given up in the caller", "function f(x) { REST return x | 0; }", "[f(i), (i < 250 ? { v: 1 } : { a: 1, v: 1 }).v, f(i + 1)]", "[299,1,300],object,false"),
        (
            "too deep",
            "function f(n) { REST return n === 0 ? 0 : f(n + 1) + 1; }",
            "i < 290 ? 0 : (() => { try { return f(1); } catch (e) { return e instanceof RangeError; } })()",
            "true,boolean,false",
        ),
        ("not too deep", "function f(n) { REST return n === 0 ? 0 : f(n - 1) + 1; }", "(() => { try { return f(i); } catch { return 'caught'; } })()", "299,number,false"),
        (
            "too deep, caught twice",
            "function f(n) { REST return f(n + 1) + 1; } function h() { try { return f(1); } catch (e) { throw [e instanceof RangeError]; } }",
            "i < 290 ? 0 : (() => { try { return h(); } catch (e) { return e[0]; } })()",
            "true,boolean,false",
        ),
        ("a callback's result", "function f(x) { REST return x | 0; }", "[3, 1, 2].map(f)", "[3,1,2],object,false"),
        ("a comparison's result", "function f(a, b) { REST return a - b | 0; }", "[30, 4, 2, 100].sort(f)", "[2,4,30,100],object,false"),
        ("collected while passed", "function f(x) { REST return { a: [x] }; }", "Array.from({ length: 50 }, (_, k) => f(k).a[0]).reduce((s, v) => s + v, 0)", "1225,number,false"),
    ] {
        same_when_compiled(what, callee, call, want);
    }
}
