//! An i32 that is the low half of an i64 is the same whatever the other half is, interpreted and in machine code.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// The type of the result and the body of functions of `$x`, an i64, and `$n`, an i32.
const BODIES: [(&str, &str); 25] = [
    ("i32", "(if (result i32) (i32.wrap_i64 (local.get $x)) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.eqz (i32.wrap_i64 (local.get $x))) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.and (i32.eqz (i32.wrap_i64 (local.get $x))) (i32.eqz (local.get $n))) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.or (i32.eqz (i32.wrap_i64 (local.get $x))) (i32.eqz (local.get $n))) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.eq (i32.wrap_i64 (local.get $x)) (local.get $n)) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.lt_u (i32.wrap_i64 (local.get $x)) (i32.const 10)) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.lt_s (i32.wrap_i64 (local.get $x)) (i32.const 0)) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(if (result i32) (i32.and (i32.wrap_i64 (local.get $x)) (i32.const -2)) (then (i32.const 1)) (else (i32.const 2)))"),
    ("i32", "(loop (br_if 0 (i32.lt_s (local.tee $n (i32.add (local.get $n) (i32.const 1))) (i32.const 9)))) (block (br_if 0 (i32.wrap_i64 (local.get $x))) (return (i32.const 7))) (local.get $n)"),
    ("i32", "(select (i32.const 1) (i32.const 2) (i32.wrap_i64 (local.get $x)))"),
    ("i32", "(select (i32.const 1) (i32.const 2) (i32.eqz (i32.wrap_i64 (local.get $x))))"),
    ("i32", "(i32.eqz (i32.wrap_i64 (local.get $x)))"),
    (
        "i32",
        "(block (block (block (block (block (br_table 0 1 2 3 4 (i32.wrap_i64 (local.get $x)))) (return (i32.const 10))) (return (i32.const 11))) (return (i32.const 12))) (return (i32.const 13))) (i32.const 14)",
    ),
    ("i32", "(i32.load8_u (i32.and (i32.wrap_i64 (local.get $x)) (i32.const 0xffff)))"),
    ("i32", "(i32.load8_u (i32.shr_u (i32.wrap_i64 (local.get $x)) (i32.const 16)))"),
    ("i32", "(i32.div_u (i32.wrap_i64 (local.get $x)) (i32.const 7))"),
    ("i32", "(i32.rem_s (i32.wrap_i64 (local.get $x)) (i32.const 7))"),
    ("i32", "(i32.shr_s (i32.wrap_i64 (local.get $x)) (local.get $n))"),
    ("i32", "(i32.rotl (i32.wrap_i64 (local.get $x)) (local.get $n))"),
    ("i32", "(i32.add (i32.clz (i32.wrap_i64 (local.get $x))) (i32.add (i32.ctz (i32.wrap_i64 (local.get $x))) (i32.popcnt (i32.wrap_i64 (local.get $x)))))"),
    ("f64", "(f64.convert_i32_u (i32.wrap_i64 (local.get $x)))"),
    ("f64", "(f64.convert_i32_s (i32.wrap_i64 (local.get $x)))"),
    ("f32", "(f32.convert_i32_u (i32.wrap_i64 (local.get $x)))"),
    ("i64", "(i64.extend_i32_u (i32.wrap_i64 (local.get $x)))"),
    ("i64", "(i64.extend_i32_s (i32.wrap_i64 (local.get $x)))"),
];

/// Every function of each low half, once with each other half: `f7(5): 1 2 1` where they differ.
const CHECK: &str = "const high = [0n, 1n, 0xfffcn << 16n, 0xffffffffn]; const low = [0n, 1n, 2n, 5n, 9n, 0x7fffffffn, 0x80000000n, 0xffffffffn]; \
    const wrong = [], all = []; for (const [name, f] of Object.entries(exports)) for (const l of low) for (const n of [0, 5]) { \
    const got = high.map((h) => String(f(BigInt.asIntN(64, h << 32n | l), n))); all.push(got[0]); if (new Set(got).size > 1) wrong.push(`${name}(${l}, ${n}): ${got.join(' ')}`); }";

fn module() -> Vec<u8> {
    let functions: Vec<_> = BODIES.iter().enumerate().map(|(i, (ty, body))| format!("(func (export \"f{i}\") (param $x i64) (param $n i32) (result {ty}) {body})")).collect();
    let functions = functions.concat();
    let text = format!("(module (memory 1) (data (i32.const 0) \"\\01\\02\\03\\04\\05\\06\\07\\08\\09\\0a\") {functions})");
    let buf = wast::parser::ParseBuffer::new(&text).expect("tokens");
    let mut module = wast::parser::parse::<wast::Wat<'_>>(&buf).unwrap_or_else(|e| panic!("{e}"));
    module.encode().expect("a module")
}

#[test]
fn the_high_half_of_a_wrapped_integer_does_not_count() {
    let platform = DefaultPlatform::default();
    let script =
        format!("(() => {{ const {{ exports }} = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({:?}))); {CHECK} return `${{wrong.join('; ')}}|${{all.join()}}`; }})()", module());
    let results = [("interpreted", Executor::default()), ("compiled", Executor::default().with_tier(Jit::from(0)))].map(|(how, executor)| {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let js = set.spawn(executor, &WebAssembly::from(Builtins));
            js.eval(&Source { text: &format!("globalThis.result = {script}"), file: "wrap.js" }, ScriptKind::Classic).expect("the script");
            js.enter(|a| {
                let text = a.get_named(Value::Object(a.context.global), "result").and_then(|v| a.to_string(v)).expect("a string");
                let (wrong, all) = text.split_once('|').expect("both parts");
                assert_eq!(wrong, "", "{how}");
                all.to_owned()
            })
        })
    });
    assert_eq!(results[0], results[1]);
}
