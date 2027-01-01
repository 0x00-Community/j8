//! WebAssembly functions that call each other, in modules with and without imported functions: interpreted and in machine code, the same function is called.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use j8builtins::Builtins;
use j8executor::{Compiled, Entry, EventLoopSet, Executor, Tier, Tiered, WasmJitFunction, WasmMachine, WebAssembly};
use j8framework::{Error, Scope, ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

fn bytes(wat: &str) -> String {
    let buffer = wast::parser::ParseBuffer::new(wat).expect("the text");
    let mut module = wast::parser::parse::<wast::Wat<'_>>(&buffer).expect("a module");
    format!("{:?}", module.encode().expect("the bytes"))
}

/// The different results of 300 times `calls`, for each executor; imported function `h.i` adds 100 and `i`.
fn run(wat: &str, calls: &str) -> Vec<(String, String)> {
    let platform = DefaultPlatform::default();
    let tiers = [0, 1, 7, 100].into_iter().flat_map(|n| [(format!("compiled after {n}"), Jit::from(n)), (format!("in the background after {n}"), Jit::from(n).in_background())]);
    let executors = core::iter::once(("interpreted".into(), Executor::default())).chain(tiers.map(|(how, jit)| (how, Executor::default().with_tier(jit))));
    let text = format!(
        "const h = new Proxy({{}}, {{ get: (_, name) => (x) => x + 100 + Number(name) }});
        const e = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({})), {{ h, g: {{ v: 7 }} }}).exports;
        let all = new Set(); for (let i = 0; i < 300; i++) all.add({calls}); [...all].join()",
        bytes(wat)
    );
    executors
        .map(|(how, executor): (String, _)| {
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let js = set.spawn(executor, &WebAssembly::from(Builtins));
                let got = js.eval(&Source { text: &text, file: "calls.js" }, ScriptKind::Classic).expect("it runs");
                (
                    how,
                    js.enter(|a| {
                        let v = a.local(&got);
                        a.to_string(v).expect("a string").as_str().to_owned()
                    }),
                )
            })
        })
        .collect()
}

/// `imports` imported functions and five that each call the one before and add a digit of their own: `$f4` gives 43215. `run` is `body`.
fn chain(imports: u32, body: &str) -> String {
    let imported: Vec<_> = (0..imports).map(|i| format!(r#"(import "h" "{i}" (func $h{i} (param i32) (result i32)))"#)).collect();
    let own: Vec<_> = (1..5_u32).map(|i| format!("(func $f{i} (param i32) (result i32) (i32.add (call $f{} (local.get 0)) (i32.const {})))", i - 1, i * 10_u32.pow(i))).collect();
    let (imported, own) = (imported.concat(), own.concat());
    format!("(module {imported} (func $f0 (param i32) (result i32) (i32.const 5)) {own} (func (export \"run\") (param $n i32) (result i32) (local $sum i32) {body}))")
}

/// Fails for every executor that gives something else.
fn gives(what: &str, wat: &str, calls: &str, expected: &str) {
    let wrong: Vec<_> = run(wat, calls).into_iter().filter(|(_, got)| got != expected).collect();
    assert!(wrong.is_empty(), "{what}: not {expected} but {wrong:?}");
}

#[test]
fn a_call_reaches_its_function_whatever_is_imported() {
    for n in 0..7 {
        gives(&format!("{n} imports, a call"), &chain(n, "(call $f4 (local.get $n))"), "e.run(3)", "43215");
        let around = "(loop $l (local.set $sum (i32.add (local.get $sum) (call $f4 (local.get $n)))) (br_if $l (local.tee $n (i32.sub (local.get $n) (i32.const 1))))) (local.get $sum)";
        gives(&format!("{n} imports, calls in a loop"), &chain(n, around), "e.run(40)", "1728600");
    }
}

#[test]
fn an_imported_function_is_called_too() {
    for n in 1..5 {
        let last = n - 1;
        let both = format!("(i32.add (call $f4 (local.get $n)) (i32.add (call $h{last} (local.get $n)) (call $h0 (local.get $n))))");
        gives(&format!("{n} imports"), &chain(n, &both), "e.run(3)", &(43215 + 103 + last + 103).to_string());
    }
}

/// What is imported but is no function takes no number among the functions.
#[test]
fn other_imports_count_for_nothing() {
    let module = chain(1, "(i32.add (global.get $g) (call $f4 (local.get $n)))").replace("(module", r#"(module (import "g" "v" (global $g i32))"#);
    let text_of = |got: &(String, String)| got.1.clone();
    assert!(run(&module, "e.run(3)").iter().map(text_of).all(|got| got == "43222"));
}

/// Counts the WebAssembly functions it compiles and those it does not.
struct Counting {
    jit: Jit,
    made: Arc<[AtomicU32; 2]>,
}

impl Tier for Counting {
    fn threshold(&self) -> u32 {
        self.jit.threshold()
    }

    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        self.jit.enter(e)
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        self.jit.osr(e, at)
    }

    fn wasm(&self, f: &WasmJitFunction<'_>) -> Compiled<WasmMachine> {
        let code = self.jit.wasm(f);
        self.made[usize::from(!matches!(code, Compiled::Ready(_)))].fetch_add(1, Ordering::Relaxed);
        code
    }
}

/// `createRealm()`: the global object of a new realm.
fn create_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(a.create_realm(&Builtins).global.into())
}

/// The functions of WebAssembly that are compiled when `script` runs first, and those that are not.
fn compiled_after(script: &str) -> [u32; 2] {
    let platform = DefaultPlatform::default();
    let made = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default().with_tier(Counting { jit: Jit::from(0), made: Arc::clone(&made) }), &WebAssembly::from(Builtins));
        js.enter(|a| {
            let native = a.context.native(a.mc, create_realm);
            a.set_named(a.context.global.into(), "createRealm", native.into())
        })
        .expect("installed");
        let module = bytes(&chain(0, "(call $f4 (local.get 0))"));
        let text = format!("{script}; new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({module}))).exports.run(3)");
        js.eval(&Source { text: &text, file: "both.js" }, ScriptKind::Classic).expect("it runs");
    });
    [0, 1].map(|i| made[i].load(Ordering::Relaxed))
}

/// Code of JavaScript is of one realm, and not compiled once there are two.
#[test]
fn webassembly_is_compiled_with_several_realms() {
    assert_eq!(compiled_after("createRealm().eval('0')"), [6, 0]);
}

#[test]
fn what_is_compiled_of_javascript_does_not_keep_webassembly_from_it() {
    let script = "function sum(o) { let s = 0; for (let i = 0; i < 100; i++) s += o.x; return s } sum({ x: 1 }); sum({ y: 1, x: 1.5 })";
    assert_eq!(compiled_after(script), [6, 0]);
}
