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
        "const h = new Proxy({{}}, {{ get: (_, name) => (x) => {{ if (x === 1000) throw {{ js: 'js' }}; return x + 100 + Number(name) }} }});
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

/// `$throw x y` throws the tag that `x` names with a value made of `y`, lets JavaScript throw, divides by 0, or gives `y`. Below it `$under` catches one tag of
/// it and throws another one.
const THROWER: &str = r#"
    (import "h" "3" (func $js (param i32) (result i32)))
    (type $both (func (result i64 i32)))
    (tag $a (param i32)) (tag $b (param i64 i32)) (tag $c)
    (func $throw (param $x i32) (param $y i64) (result i64)
        (if (i32.eq (local.get $x) (i32.const 1)) (then (throw $a (i32.wrap_i64 (local.get $y)))))
        (if (i32.eq (local.get $x) (i32.const 2)) (then (throw $b (i64.shl (local.get $y) (i64.const 33)) (i32.const 7))))
        (if (i32.eq (local.get $x) (i32.const 3)) (then (throw $c)))
        (if (i32.eq (local.get $x) (i32.const 4)) (then (drop (call $js (i32.const 1000)))))
        (if (i32.eq (local.get $x) (i32.const 5)) (then (drop (i32.div_s (i32.const 1) (i32.const 0)))))
        (local.get $y))
    (func $under (param $x i32) (param $y i64) (result i64)
        (block $c (try_table (result i64) (catch $c $c) (call $throw (local.get $x) (local.get $y))) (return))
        (throw $a (i32.const 55)))"#;

/// What `e.run(i % 6)` gives for 300 `i`, what it throws as `!` and something of it.
fn thrown(what: &str, body: &str, expected: &str) {
    let module = format!("(module {THROWER} (func (export \"run\") (param $x i32) (result i64) {body}))");
    let call = "(() => { try { return e.run(i % 6) } catch (x) { return '!' + (x.js ?? x.name ?? x.constructor.name) } })()";
    gives(what, &module, call, expected);
}

/// A handler gets what was thrown, and the locals as they were then, wherever the call is.
#[test]
fn what_is_thrown_is_caught() {
    for callee in ["$throw", "$under"] {
        let c = if callee == "$throw" { "3000" } else { "1055" };
        let body = format!(
            r"(local $n i64) (local.set $n (i64.const 1))
            (i64.add (i64.const 5) (block $out (result i64)
                (block $c
                    (block $b (type $both)
                        (i64.extend_i32_s (block $a (result i32)
                            (br $out (try_table (result i64) (catch $a $a) (catch $c $c) (catch $b $b)
                                (local.set $n (i64.const 2))
                                (i64.add (i64.extend_i32_u (i32.add (i32.const 16) (i32.wrap_i64 (call {callee} (local.get $x) (i64.const 50)))))
                                    (call {callee} (i32.const 0) (i64.const 1)))))))
                        (br $out (i64.add (i64.const 1000))))
                    (i64.extend_i32_u) (br $out (i64.add)))
                (i64.mul (local.get $n) (i64.const 1500))))"
        );
        let c = c.parse::<u32>().expect("a number") + 5;
        thrown(callee, &body, &format!("72,1055,429496729612,{c},!js,!RuntimeError"));
    }
}

/// What lies on the stack under a `try_table` stays there, also where an inner one puts what it catches.
#[test]
fn values_under_a_handler_stay() {
    let inner = r"(i64.sub (i64.const 200) (block $in (result i64)
        (block $b (type $both) (br $in (try_table (result i64) (catch $b $b) (call $throw (local.get $x) (i64.const 1)))))
        (drop)))";
    let body = format!(
        r"(i64.add (i64.const 7) (i64.mul (i64.const 3) (block $out (result i64)
            (i64.extend_i32_s (block $a (result i32) (br $out (try_table (result i64) (catch $a $a) {inner})))))))"
    );
    thrown("nested", &body, "604,10,-25769803169,!Exception,!js,!RuntimeError");
}

/// A reference to an exception throws it again, as it is; one that JavaScript threw as well.
#[test]
fn a_caught_exception_is_thrown_again() {
    let body = r"(local $e exnref)
        (block $any (result exnref) (return (try_table (result i64) (catch_all_ref $any) (call $throw (local.get $x) (i64.const 9)))))
        (local.set $e)
        (block $a (result i32) (try_table (catch $a $a) (throw_ref (local.get $e))) (unreachable))
        (i64.extend_i32_s)";
    thrown("again", body, "9,!Exception,!js,!RuntimeError");
}

/// Machine code that is entered in the middle of a loop has the handlers around it.
#[test]
fn a_loop_goes_on_after_what_it_caught() {
    let body = r"(local $i i32) (local $sum i64)
        (loop $next
            (block $done
                (block $a (result i32)
                    (local.set $sum (i64.add (local.get $sum) (try_table (result i64) (catch $a $a) (catch_all $done)
                        (call $throw (i32.rem_u (local.get $i) (i32.const 4)) (i64.extend_i32_u (local.get $i))))))
                    (br $done))
                (i64.mul (i64.extend_i32_s) (i64.const -1)) (local.set $sum (i64.add (local.get $sum))))
            (br_if $next (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (i32.const 1000))))
        (local.get $sum)";
    thrown("a loop", body, "-250");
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
