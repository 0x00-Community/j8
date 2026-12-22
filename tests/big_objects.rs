use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{ScriptKind, Source};
use j8platform::DefaultPlatform;

const TOO_LONG: &str = "RangeError: Invalid string length";

fn with_loop<R>(jit: bool, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
        let js = set.spawn(executor, &Builtins);
        f(&js)
    })
}

/// Runs `body` as a function body and gives back what it returned as text, or the name and message of what it threw.
fn outcome(js: &EventLoop<'_>, body: &str) -> String {
    let wrapped = format!("globalThis.result = (() => {{ try {{ return String((() => {{ {body} }})()) }} catch (e) {{ return e.name + ': ' + e.message }} }})()");
    js.eval(&Source { text: &wrapped, file: "main.js" }, ScriptKind::Classic).expect("the script runs");
    let v = js.eval(&Source { text: "var r = globalThis.result; globalThis.result = undefined; r", file: "check.js" }, ScriptKind::Classic).expect("the result is there");
    js.enter(|a| {
        let v = a.local(&v);
        String::from(&**a.to_string(v).expect("the result is a string"))
    })
}

fn in_both(f: impl Fn(&EventLoop<'_>)) {
    with_loop(false, &f);
    with_loop(true, &f);
}

#[test]
fn a_string_past_128_mib_is_made_by_plus() {
    in_both(|js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(7e7) + 'b'; return s.length"), "70000001");
        assert_eq!(outcome(js, "return s.charCodeAt(7e7) === 98 && s.charCodeAt(69999999) === 97"), "true");
        assert_eq!(outcome(js, "function add(x, y) { return x + y } let t = ''; for (let i = 0; i < 3; i++) t = add(s, 'c'); return t.length"), "70000002");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn plus_past_the_string_limit_is_a_range_error() {
    in_both(|js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return s + s + s"), TOO_LONG);
        assert_eq!(outcome(js, "function add(x, y) { return x + y } let t; for (let i = 0; i < 3; i++) t = add(add(s, s), s); return t"), TOO_LONG);
        assert_eq!(outcome(js, "return `${s}${s}${s}`"), TOO_LONG);
        assert_eq!(outcome(js, "return (s + s.slice(24)).length"), "536870888", "a string of exactly the limit is made");
        assert_eq!(outcome(js, "return (s + s.slice(23)).length"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn joining_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return s.concat(s, s)"), TOO_LONG);
        assert_eq!(outcome(js, "return [s, s, s].join('')"), TOO_LONG);
        assert_eq!(outcome(js, "return Array.prototype.join.call({ length: 3, 0: s, 1: s, 2: s }, '')"), TOO_LONG);
        assert_eq!(outcome(js, "return [s, s, s].toLocaleString()"), TOO_LONG);
        assert_eq!(outcome(js, "return 'ab'.repeat(2 ** 28)"), TOO_LONG);
        assert_eq!(outcome(js, "return 'a'.padStart(2 ** 29)"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn replacing_all_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return s.replaceAll('a', 'aa')"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn replacing_by_pattern_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return s.replace(/a/g, 'aa')"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn replacing_by_group_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return 'a'.repeat(2 ** 20).replace(/(a)/g, '$1' + 'b'.repeat(2 ** 10))"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn replacing_by_function_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "const b = 'b'.repeat(2 ** 10); return 'a'.repeat(2 ** 20).replaceAll('a', () => b)"), TOO_LONG);
        assert_eq!(outcome(js, "return 'x'.replaceAll('', s + s)"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn writing_json_past_the_limit_throws_a_range_error() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "globalThis.s = 'a'.repeat(2 ** 28); return s.length"), "268435456");
        assert_eq!(outcome(js, "return JSON.stringify([s, s, s])"), TOO_LONG);
        assert_eq!(outcome(js, "return JSON.stringify({ a: s, b: s, c: s })"), TOO_LONG);
        assert_eq!(outcome(js, "return String.raw({ raw: [s, s, s] }, 1, 2)"), TOO_LONG);
        assert_eq!(outcome(js, "return 'still alive ' + s.length"), "still alive 268435456");
        assert_eq!(outcome(js, "globalThis.s = undefined; return 'gone'"), "gone");
    });
}

#[test]
fn escaping_builtins_stop_at_the_limit() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "return JSON.stringify('\\0'.repeat(2 ** 27))"), TOO_LONG);
        assert_eq!(outcome(js, "return encodeURIComponent('\\u00e9'.repeat(2 ** 27))"), TOO_LONG);
        assert_eq!(outcome(js, "return new Uint8Array(3 * 2 ** 27 + 3).toBase64()"), TOO_LONG);
        assert_eq!(outcome(js, "return new Uint8Array(3 * 2 ** 20).toBase64().length"), "4194304");
    });
}

#[test]
fn two_long_keys_are_two_properties() {
    with_loop(false, |js| {
        assert_eq!(outcome(js, "const o = {}; o['a'.repeat(7e7)] = 1; o['b'.repeat(7e7)] = 2; return Object.keys(o).length + ' ' + Object.keys(o)[1].length"), "2 70000000");
    });
}
