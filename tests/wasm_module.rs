//! A compiled `WebAssembly.Module` taken out of one realm and made again in another ([`WasmModuleHandle`]).

use std::num::NonZeroUsize;
use std::thread;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WasmModuleHandle, WebAssembly};
use j8framework::{Error, Intrinsics, ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

const MODULE: &str = r#"(module
    (import "host" "add" (func $add (param i32 i32) (result i32)))
    (global $calls (mut i32) (i32.const 0))
    (func (export "answer") (result i32) (i32.const 42))
    (func (export "calls") (result i32) (global.set $calls (call $add (global.get $calls) (i32.const 1))) (global.get $calls))
    (func (export "sum") (param $n i32) (result i32) (local $s i32)
        (loop (local.set $s (i32.add (local.get $s) (local.get $n))) (br_if 0 (local.tee $n (i32.sub (local.get $n) (i32.const 1))))) (local.get $s))
    (@custom "note" "hello"))"#;

const SEEN: &str = "JSON.stringify([module instanceof WebAssembly.Module, WebAssembly.Module.exports(module).map(e => `${e.name}:${e.kind}`), \
    WebAssembly.Module.imports(module).map(i => `${i.module}.${i.name}:${i.kind}`), String.fromCharCode(...new Uint8Array(WebAssembly.Module.customSections(module, 'note')[0])), \
    (() => { const { answer, calls, sum } = new WebAssembly.Instance(module, { host: { add: (x, y) => x + y } }).exports; calls(); return [answer(), calls(), sum(100000)]; })()])";

const EXPECTED: &str = r#"[true,["answer:function","calls:function","sum:function"],["host.add:function"],"hello",[42,2,705082704]]"#;

fn bytes() -> Vec<u8> {
    let buf = wast::parser::ParseBuffer::new(MODULE).expect("tokens");
    let mut module = wast::parser::parse::<wast::Wat<'_>>(&buf).unwrap_or_else(|e| panic!("{e}"));
    module.encode().expect("a module")
}

fn with_js<R>(jit: bool, intrinsics: &(impl Intrinsics + Sync), f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let executor = if jit { Executor::default().with_tier(Jit::from(0)) } else { Executor::default() };
        f(&set.spawn(executor, intrinsics))
    })
}

fn text(js: &EventLoop<'_>, script: &str) -> String {
    let v = js.eval(&Source { text: script, file: "module.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{script}: {e:?}"));
    js.enter(|a| {
        let v = a.local(&v);
        a.to_string(v).expect("a string").as_str().to_owned()
    })
}

fn handle(js: &EventLoop<'_>, script: &str) -> Option<WasmModuleHandle> {
    let v = js.eval(&Source { text: script, file: "module.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{script}: {e:?}"));
    js.enter(|a| WasmModuleHandle::of(a.local(&v)))
}

fn receive(js: &EventLoop<'_>, handle: &WasmModuleHandle) {
    js.enter(|a| {
        let module = handle.module(a)?;
        a.set_named(Value::Object(a.context.global), "module", module.into())
    })
    .expect("a module of this realm");
}

#[test]
fn handles_tell_a_module_from_another_and_how_large_it_is() {
    with_js(false, &WebAssembly::from(Builtins), |js| {
        let made = format!("globalThis.bytes = new Uint8Array({:?}); globalThis.module = new WebAssembly.Module(bytes)", bytes());
        let first = handle(js, &made).expect("a module");
        let (same, other) = (handle(js, "module").expect("a module"), handle(js, "new WebAssembly.Module(bytes)").expect("a module"));
        assert!(first.address() == same.address() && first.address() != other.address());
        assert!(first.size() > bytes().len(), "{}", first.size());
    });
}

#[test]
fn a_module_goes_to_other_threads_and_outlives_where_it_was_compiled() {
    for jit in [false, true] {
        let handle = with_js(jit, &WebAssembly::from(Builtins), |js| {
            text(js, &format!("globalThis.module = new WebAssembly.Module(new Uint8Array({:?})); ''", bytes()));
            assert_eq!(text(js, SEEN), EXPECTED, "jit {jit}: where it was compiled, and its loop was hot");
            handle(js, "module").expect("a module")
        });
        thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    with_js(jit, &WebAssembly::from(Builtins), |js| {
                        for _ in 0..2 {
                            receive(js, &handle);
                            assert_eq!(text(js, SEEN), EXPECTED, "jit {jit}");
                        }
                        text(js, "globalThis.first = module; ''");
                        receive(js, &handle);
                        assert_eq!(text(js, "first === module"), "false", "a new object each time");
                    });
                });
            }
        });
    }
}

#[test]
fn the_module_is_one_of_the_running_realm_whatever_its_script_did() {
    with_js(false, &WebAssembly::from(Builtins), |js| {
        let handle = handle(js, &format!("new WebAssembly.Module(new Uint8Array({:?}))", bytes())).expect("a module");
        text(js, "globalThis.Module = WebAssembly.Module; WebAssembly = undefined; ''");
        receive(js, &handle);
        assert_eq!(text(js, "module instanceof Module && Module.exports(module).length"), "3");
        js.enter(|a| {
            let frame = a.create_realm(&WebAssembly::from(Builtins));
            let module = a.enter_realm(frame, |a| handle.module(a)).expect("a module of the frame");
            a.set_named(Value::Object(a.context.global), "module", module.into())?;
            a.set_named(Value::Object(a.context.global), "frame", frame.global.into())
        })
        .expect("a frame");
        assert_eq!(text(js, "[module instanceof Module, module instanceof frame.WebAssembly.Module, Module.exports(module).length].join()"), "false,true,3");
    });
}

#[test]
fn only_a_module_itself_has_a_handle() {
    with_js(false, &WebAssembly::from(Builtins), |js| {
        text(js, &format!("globalThis.module = new WebAssembly.Module(new Uint8Array({:?})); ''", bytes()));
        for none in
            ["Object.create(WebAssembly.Module.prototype)", "Object.setPrototypeOf({}, module)", "new Proxy(module, {})", "new WebAssembly.Memory({ initial: 1 })", "WebAssembly.Module", "({})", "1"]
        {
            assert!(handle(js, none).is_none(), "{none}");
        }
        assert!(handle(js, "Object.setPrototypeOf(module, null)").is_some(), "it is a module without its prototype too");
    });
}

#[test]
fn a_realm_without_web_assembly_throws() {
    let handle = with_js(false, &WebAssembly::from(Builtins), |js| handle(js, &format!("new WebAssembly.Module(new Uint8Array({:?}))", bytes())).expect("a module"));
    with_js(false, &Builtins, |js| {
        js.enter(|a| {
            assert!(matches!(handle.module(a), Err(Error::Exception)));
            let e = a.take_exception();
            assert_eq!(a.to_string(e).expect("a string").as_str(), "TypeError: this realm has no WebAssembly");
        });
    });
}

const THROWING: &str = r#"(module
    (import "host" "f" (func $f (param i32)))
    (tag $t (export "t") (param i32))
    (global $cleaned (export "cleaned") (mut i32) (i32.const 0))
    (func (export "clean") (param i32) try (call $f (local.get 0)) catch_all (global.set $cleaned (i32.add (global.get $cleaned) (i32.const 1))) rethrow 0 end)
    (func (export "take") (param i32) (result i32) try (result i32) (call $f (local.get 0)) i32.const -1 catch $t end))"#;

#[test]
fn exceptions_of_the_first_proposal_pass_between_script_and_module() {
    let buf = wast::parser::ParseBuffer::new(THROWING).expect("tokens");
    let bytes = wast::parser::parse::<wast::Wat<'_>>(&buf).unwrap_or_else(|e| panic!("{e}")).encode().expect("a module");
    let script = format!(
        "const thrown = new Error('own');
        const {{ t, cleaned, clean, take }} = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({bytes:?})), {{ host: {{ f(how) {{
            if (how === 1) throw thrown;
            if (how === 2) throw new WebAssembly.Exception(t, [42], {{ traceStack: true }});
        }} }} }}).exports;
        const of = (f) => {{ try {{ return f() }} catch (e) {{ return e }} }};
        clean(0);
        const traced = of(() => clean(2)), plain = new WebAssembly.Exception(t, [1]);
        JSON.stringify([of(() => clean(1)) === thrown, traced.is(t), traced.getArg(t, 0), cleaned.value, take(0), take(2), of(() => take(1)) === thrown,
            /^Error\\n    at f /.test(traced.stack), plain.stack === undefined, Object.hasOwn(plain, 'stack')])"
    );
    with_js(false, &WebAssembly::from(Builtins), |js| assert_eq!(text(js, &script), "[true,true,42,2,-1,42,true,true,true,false]"));
}

/// Random programs with loops, jumps, tables and memory. The expected file has what V8 says of their results, as hashes of 50 each.
#[test]
fn programs_give_what_they_give_in_v8() {
    let intrinsics = WebAssembly::from(Builtins);
    for jit in [false, true] {
        let got = with_js(jit, &intrinsics, |js| text(js, include_str!("wasm_programs.js")));
        assert_eq!(got.trim_end(), include_str!("wasm_programs.expected").trim_end(), "compiled: {jit}");
    }
}
