//! Structs and arrays of WebAssembly as JavaScript sees them: without properties, and refusing to be given or to lose any, interpreted and in machine code.

use core::fmt::Write;

use j8builtins::Builtins;
use j8executor::{Executor, WebAssembly};
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const MODULE: &str = r#"(module (type $s (struct (field (mut i32)))) (type $a (array (mut i32)))
    (func (export "struct") (result anyref) (struct.new $s (i32.const 42)))
    (func (export "array") (result anyref) (array.new $a (i32.const 5) (i32.const 42)))
    (func (export "first") (param anyref) (result i32) (struct.get $s 0 (ref.cast (ref $s) (local.get 0)))))"#;

/// Each is done to an ordinary object many times first, so that what is remembered of it, or compiled for it, meets the other kind.
const CASES: &[(&str, &str)] = &[
    ("o.a = 1", "TypeError"),
    ("o[0] = 1", "TypeError"),
    ("o[Symbol.iterator] = 1", "TypeError"),
    ("delete o.a", "TypeError"),
    ("delete o[0]", "TypeError"),
    ("delete o[Symbol.iterator]", "TypeError"),
    ("Reflect.set(o, 'a', 1)", "TypeError"),
    ("Reflect.deleteProperty(o, 'a')", "TypeError"),
    ("Object.create(o).a = 1", "TypeError"),
    ("Object.defineProperty(o, 'a', { value: 1, configurable: true })", "TypeError"),
    ("Reflect.defineProperty(o, 'a', { value: 1, configurable: true })", "false"),
    ("Reflect.set({}, 'a', 1, o)", "false"),
    ("o.a", "undefined"),
    ("o[0]", "undefined"),
    ("Object.create(o).a", "undefined"),
    ("'a' in o", "false"),
    ("Reflect.ownKeys(o).length", "0"),
];

const ONCE: &[(&str, &str)] = &[
    ("Object.preventExtensions(o)", "TypeError"),
    ("Reflect.preventExtensions(o)", "false"),
    ("Object.seal(o)", "TypeError"),
    ("Object.freeze(o)", "TypeError"),
    ("Object.isExtensible(o)", "false"),
    ("Object.isFrozen(o)", "true"),
    ("Object.getPrototypeOf(o)", "null"),
    ("Object.setPrototypeOf(o, {})", "TypeError"),
    ("JSON.stringify(o)", "{}"),
    ("new WeakMap([[o, 1]]).get(o)", "1"),
];

#[test]
fn structs_and_arrays_refuse_changes() {
    let buffer = wast::parser::ParseBuffer::new(MODULE).expect("the text");
    let bytes = wast::parser::parse::<wast::Wat<'_>>(&buffer).expect("a module").encode().expect("the bytes");
    let mut text = format!("const wasm = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({bytes:?}))).exports, wrong = [];\n");
    for (cases, warm) in [(CASES, 200), (ONCE, 0)] {
        for (case, want) in cases {
            for strict in ["", "'use strict';"] {
                write!(
                    text,
                    "{{ const f = function (o) {{ {strict} return {case}; }}, say = o => {{ try {{ return String(f(o)); }} catch (e) {{ return e.name; }} }};
                    for (let i = 0; i < {warm}; i++) say({{}});
                    for (const kind of ['struct', 'array']) for (let i = 0; i < 3; i++) {{ const got = say(wasm[kind]()); if (got !== {want:?}) wrong.push(kind + ', ' + {case:?} + ': ' + got); }} }}\n"
                )
                .expect("a string takes all");
            }
        }
    }
    // an object of one's own that is only not extensible stays silent, and a struct is still one for WebAssembly
    text += "const plain = Object.preventExtensions({}); plain.a = 1; if ('a' in plain || delete plain.a !== true) wrong.push('a plain object');
        const s = wasm.struct(); try { s.a = 1; } catch {} if (wasm.first(s) !== 42) wrong.push('the struct');
        wrong.join('\\n')";
    let platform = DefaultPlatform::default();
    let executors = core::iter::once(("interpreted".to_owned(), Executor::default())).chain([1, 20].map(|n| (format!("compiled after {n}"), Executor::default().with_tier(Jit::from(n)))));
    for (how, executor) in executors {
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let cx = isolate.create_context(&WebAssembly::from(Builtins));
        let got = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "objects.js" }).expect("it runs");
        let wrong = isolate.enter(&cx, &executor, |a| {
            let v = a.local(&got);
            a.to_string(v).expect("a string").as_str().to_owned()
        });
        assert_eq!(wrong, "", "{how}");
    }
}
