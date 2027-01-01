//! WebAssembly functions that call each other, in modules with and without imported functions: interpreted and in machine code, the same function is called.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use j8builtins::Builtins;
use j8executor::{Compiled, Entry, EventLoopSet, Executor, Tier, Tiered, WasmEntrance, WasmJitFunction, WebAssembly};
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

/// Counts the WebAssembly functions it compiles for calls, those for a loop, and those it does not.
struct Counting {
    jit: Jit,
    made: Arc<[AtomicU32; 3]>,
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

    fn wasm(&self, f: WasmJitFunction) -> Compiled<u64> {
        let entrance = f.entrance;
        let code = self.jit.wasm(f);
        let at = match (code, entrance) {
            (Compiled::Ready(_), WasmEntrance::Call) => 0,
            (Compiled::Ready(_), WasmEntrance::Loop) => 1,
            _ => 2,
        };
        self.made[at].fetch_add(1, Ordering::Relaxed);
        code
    }
}

/// `createRealm()`: the global object of a new realm.
fn create_realm<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(a.create_realm(&Builtins).global.into())
}

/// What is compiled at `threshold` of the module `wat`, whose exports `script` has as `e`, as `Counting` counts it.
fn compiled(threshold: u32, wat: &str, script: &str) -> [u32; 3] {
    let platform = DefaultPlatform::default();
    let made = Arc::new([0; 3].map(AtomicU32::new));
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default().with_tier(Counting { jit: Jit::from(threshold), made: Arc::clone(&made) }), &WebAssembly::from(Builtins));
        js.enter(|a| {
            let native = a.context.native(a.mc, create_realm);
            a.set_named(a.context.global.into(), "createRealm", native.into())
        })
        .expect("installed");
        let text = format!("const e = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({}))).exports; {script}", bytes(wat));
        js.eval(&Source { text: &text, file: "both.js" }, ScriptKind::Classic).expect("it runs");
    });
    [0, 1, 2].map(|i| made[i].load(Ordering::Relaxed))
}

/// The functions of WebAssembly that are compiled when `script` runs first.
fn compiled_after(script: &str) -> [u32; 3] {
    compiled(0, &chain(0, "(call $f4 (local.get 0))"), &format!("{script}; e.run(3)"))
}

/// A large function takes long to compile, so each way into it waits for no other.
#[test]
fn a_function_is_compiled_for_what_it_is_hot_from() {
    let wat = r#"(module (func (export "sum") (param $n i32) (result i32) (local $sum i32)
        (block $done (loop $next
            (br_if $done (i32.eqz (local.get $n)))
            (local.set $sum (i32.add (local.get $sum) (local.get $n)))
            (local.set $n (i32.sub (local.get $n) (i32.const 1)))
            (br $next)))
        (local.get $sum)))"#;
    let sum = |n: u32, times: u32, of: u32| format!("let s = 0; for (let i = 0; i < {times}; i++) s += e.sum({n}); if (s !== {of}) throw s;");
    assert_eq!(compiled(50, wat, &sum(0, 200, 0)), [1, 0, 0], "called");
    assert_eq!(compiled(50, wat, &sum(1000, 1, 500_500)), [0, 1, 0], "looping");
    assert_eq!(compiled(50, wat, &sum(10, 200, 11_000)), [1, 1, 0], "both");
}

/// Code of JavaScript is of one realm, and not compiled once there are two.
#[test]
fn webassembly_is_compiled_with_several_realms() {
    assert_eq!(compiled_after("createRealm().eval('0')"), [6, 0, 0]);
}

#[test]
fn what_is_compiled_of_javascript_does_not_keep_webassembly_from_it() {
    let script = "function sum(o) { let s = 0; for (let i = 0; i < 100; i++) s += o.x; return s } sum({ x: 1 }); sum({ y: 1, x: 1.5 })";
    assert_eq!(compiled_after(script), [6, 0, 0]);
}

/// Programs of `wasm_programs.js` from other seeds: the number of each, its result, and its bytes. In machine code for arm64 they lost the upper half of a
/// value of 64 bits: it came over one edge as a shorter number that was loaded, over another one whole, and was read back from the stack as the former (#271).
const HALVED: &[(u32, &str, &str)] = &[
    (
        213,
        "-1826611183741",
        "0061736d0100000001160260037f7f7e017e600a7f7f7f7f7f7e7e7e7e7e017e030302000105030100010606017f0141050b07090201660001016d02000afb01020b00200020016bac20028a0bec0101067f2002418080207104404102210f0340411028002441ff3f71280004ad2107200f417f6a220f0d000b200041fc1f7142013e000c4102210f034041c084f20020016a2104200f417f6a220f0d000b052000210420032102200441fc1f712007200720001b3d00040b4103210f03400240200241ff07712800002400200241fc1f712e00642103410c20014f0d0041c3843d20004604402004c02400200221012004210120024180d8397624000b410320016b2103200021040b200f417f6a220f0d000b2000ad2001ad2002ad2003ad2004ad200520062007200820097d85857d8585857d7d2300ac850b",
    ),
    (
        453,
        "-7785804720644",
        "0061736d0100000001160260037f7f7e017e600a7f7f7f7f7f7e7e7e7e7e017e030302000105030100010606017f0141050b07090201660001016d02000ad502020b00200020016aad20028a0bc60201067f20054201530440200041ff0771350008210720022200044020012102200121014107210c03402009210520002101200c417f6a220c04400c010b0b4104210c0340411028006441ff3f71200542808080f0ce0541071b3e0000200c417f6a220c0d000b0b420721060b4102210c03400240200141ffffffff0778240020072109200441808010710d0020042102200421042004417f20046c200742f1e8aadfa1027c100021062004200271044041102800c00141ff3f714121c13600ac02200221042001210041e0d22341ff0b28007a200920058a100021060520002102200121002000200477220321010b0b200c417f6a220c0d000b428080c0e9830150210320004541fc1f713300002105411028006041ff3f712800e80721022000ad2001ad2002ad2003ad2004ad200520062007200820097c7c7c7d7d7c85857d2300ac850b",
    ),
    (
        1151,
        "-9877929363897",
        "0061736d0100000001160260037f7f7e017e600a7f7f7f7f7f7e7e7e7e7e017e030302000105030100010606017f0141050b07090201660001016d02000af202020b002000200173ac20027c0be30201067f4106210f0340024002400240200942f1e8aadfa102514103710e020001020b200441ff077120093e00ac020240024002402006a74103710e020001020b2001210420032101412120036a418080efb50120001b21010c010b200420027341fc1f714280809cab03793d0000420121090b0b200520088920077b5721020b2002410741808082b3071b0440418080861741fc1f71200141ff1f713000083e000c0b200f417f6a220f0d000b200041808001710440410120004b04402006a70440200241fc1f71200141ff07713400083d000c200141808080807820021b41ff0771200336000c41800241ff0771310008220921070b0b200241026a24000b20014180c08fae0141076c200642c000851000210842ff0142808e0988428080808080c0e72642c00084512103200441ff1f71418ead07ad3d00ac022000ad2001ad2002ad2003ad2004ad200520062007200820097d7d85857c857c7c7c2300ac850b",
    ),
];

#[test]
fn a_value_of_64_bits_is_read_back_whole() {
    let platform = DefaultPlatform::default();
    for &(number, expected, module) in HALVED {
        let text = format!(
            "const t = {number}, {{ f, m }} = new WebAssembly.Instance(new WebAssembly.Module(Uint8Array.from('{module}'.match(/../g), b => parseInt(b, 16)))).exports;
            const view = new Uint32Array(m.buffer); for (let k = 0; k < 2400; k++) view[k] = Math.imul(k + t, 2654435761);
            let r = f(t, -t, 5, 1 << (t % 32), -7, 1n, -1n, BigInt(t) << 33n, 3n, -9n), s = 0;
            for (let k = 0; k < 4000; k++) s = Math.imul(s ^ view[k], 16777619);
            String(r ^ BigInt(s))"
        );
        for (how, executor) in [("interpreted", Executor::default()), ("compiled", Executor::default().with_tier(Jit::from(0)))] {
            let got = EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let js = set.spawn(executor, &WebAssembly::from(Builtins));
                let got = js.eval(&Source { text: &text, file: "halved.js" }, ScriptKind::Classic).expect("it runs");
                js.enter(|a| {
                    let v = a.local(&got);
                    a.to_string(v).expect("a string").as_str().to_owned()
                })
            });
            assert_eq!(got, expected, "{number}, {how}");
        }
    }
}
