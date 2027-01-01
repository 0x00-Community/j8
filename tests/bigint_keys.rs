//! A bigint as the name of a property: the name is its decimal digits, however it is written. V8 gives the same answers.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, Source};
use j8platform::DefaultPlatform;

const RIGHT: [(&str, &str); 9] = [
    ("Object.keys({1n: 0, 0x10n: 0, 0b11n: 0, 0o17n: 0}).join()", "1,3,15,16"),
    ("({12345678901234567890123n: 7})['12345678901234567890123']", "7"),
    ("const o = {1n() {}, 2n: () => 0, get 3n() { return 1; }}; [o[1].name, o[2].name, Object.getOwnPropertyDescriptor(o, 3).get.name].join()", "1,2,get 3"),
    ("class C { 1n() {} static 2n = () => 0; get 3n() { return 1; } } [C.prototype[1].name, C[2].name, Object.getOwnPropertyDescriptor(C.prototype, 3).get.name].join()", "1,2,get 3"),
    ("const {1n: a, 0x2n: b, ...rest} = {1: 'x', 2: 'y', 3: 'z'}; [a, b, Object.keys(rest)].join()", "x,y,3"),
    ("let a; ({1n: a} = {1: 'x'}); a", "x"),
    ("const o = {m() { return super.toString === Object.prototype.toString; }, 5n() { return super.toString === Object.prototype.toString; }}; o.m() && o[5]()", "true"),
    // Computed ones are values like any other
    ("const o = {[1n]: () => 0, [2n]() {}}; [o[1].name, o[2].name].join()", "1,2"),
    ("let n = 0; const o = {[(n++, 1n)]: 0, [(n++, '__proto__')]: 1}; [n, Object.keys(o)].join()", "2,1,__proto__"),
];

const WRONG: [&str; 5] = ["({-1n: 0})", "({1.5n: 0})", "({01n: 0})", "({1n})", "({1n: a} = {1: 0}, {1n} = {})"];

#[test]
fn a_bigint_names_a_property_by_its_digits() {
    let platform = DefaultPlatform::default();
    let executor = Executor::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    for (text, want) in RIGHT {
        let context = isolate.create_context(&Builtins);
        let value = executor.eval(&mut isolate, &context, &Source { text, file: "keys.js" }).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        let got = isolate.enter(&context, &executor, |a| {
            let value = a.local(&value);
            String::from(&**a.to_string(value).expect("a string"))
        });
        assert_eq!(got, want, "{text}");
    }
    for text in WRONG {
        let context = isolate.create_context(&Builtins);
        let refused = executor.eval(&mut isolate, &context, &Source { text, file: "keys.js" });
        assert!(matches!(refused, Err(Error::Syntax(_))), "{text}: {:?}", refused.err());
    }
}
