//! The heap is collected while WebAssembly waits for a function of the host's: what its frames hold is kept and follows what moves, interpreted and in machine
//! code.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor, WebAssembly};
use j8framework::{CreateParams, ScriptKind, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

fn bytes(wat: &str) -> String {
    let buffer = wast::parser::ParseBuffer::new(wat).expect("the text");
    let mut module = wast::parser::parse::<wast::Wat<'_>>(&buffer).expect("a module");
    format!("new Uint8Array({:?})", module.encode().expect("the bytes"))
}

fn collections(js: &EventLoop<'_>) -> u64 {
    js.enter(|a| a.mc.generation())
}

/// What `text` gives and how often the heap was collected meanwhile, for each executor and each `threshold` of bytes.
fn run(text: &str, thresholds: &[usize]) -> Vec<(String, String, u64)> {
    let platform = DefaultPlatform::default();
    let mut all = Vec::new();
    for &threshold in thresholds {
        let tiers = [0, 1, 7].into_iter().flat_map(|n| [(format!("compiled after {n}"), Jit::from(n)), (format!("in the background after {n}"), Jit::from(n).in_background())]);
        let executors = core::iter::once(("interpreted".to_owned(), Executor::default())).chain(tiers.map(|(how, jit)| (how, Executor::default().with_tier(jit))));
        for (how, executor) in executors {
            all.push(EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let params = CreateParams { collect_threshold: NonZeroUsize::new(threshold), ..CreateParams::default() };
                let js = set.spawn_with_params(executor, &WebAssembly::from(Builtins), params);
                let before = collections(&js);
                let got = js.eval(&Source { text, file: "collected.js" }, ScriptKind::Classic).expect("it runs");
                let said = js.enter(|a| {
                    let v = a.local(&got);
                    a.to_string(v).expect("a string").as_str().to_owned()
                });
                (format!("{how}, {threshold} bytes"), said, collections(&js) - before)
            }));
        }
    }
    all
}

/// A program of WebAssembly that runs for long and calls the host often, as one with files does, leaves garbage in the host's functions.
#[test]
fn garbage_the_host_makes_in_one_long_call_is_collected() {
    let module = bytes(
        r#"(module (import "host" "read" (func $read (param i32) (result i32)))
            (func (export "main") (param $n i32) (result i32) (local $sum i32)
                (loop $more (local.set $sum (i32.add (local.get $sum) (call $read (local.get $n)))) (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
                (local.get $sum)))"#,
    );
    let text = format!(
        "const {{ main }} = new WebAssembly.Instance(new WebAssembly.Module({module}), {{ host: {{ read: n => ('/a/b/' + n).split('/').map(part => [part, part.length]).length }} }}).exports;
        main(50_000)"
    );
    for (how, sum, collections) in run(&text, &[1 << 20]) {
        assert_eq!(sum, "200000", "{how}");
        assert!(collections > 10, "{how}: {collections}");
    }
}

const REFERENCES: &str = r#"(module
    (type $node (struct (field $v i32) (field $next (mut (ref null $node)))))
    (type $un (func (param i32) (result i32)))
    (import "host" "churn" (func $churn (param i32) (result i32)))
    (import "host" "same" (func $same (param externref externref) (result i32)))
    (import "host" "fail" (func $fail (param i32)))
    (import "host" "again" (func $again (param i32 externref) (result i32)))
    (tag $t (param i32 externref))
    (table $fs (export "fs") 4 funcref)
    (elem (i32.const 0) $double $churning)
    (func $double (type $un) (i32.mul (local.get 0) (i32.const 2)))
    (func $churning (type $un) (call $churn (local.get 0)))

    ;; a list on the heap of WebAssembly's objects, with its head in a local and a node on the operand stack under each call
    (func (export "list") (param $n i32) (result i32) (local $head (ref null $node)) (local $sum i32)
        (loop $more
            (local.set $head (struct.new $node (call $churn (local.get $n)) (local.get $head)))
            (struct.set $node $next (struct.new $node (i32.const 7) (ref.null $node)) (block (result (ref null $node)) (drop (call $churn (i32.const 1))) (local.get $head)))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (loop $walk
            (local.set $sum (i32.add (local.get $sum) (struct.get $node $v (local.get $head))))
            (local.set $head (struct.get $node $next (local.get $head)))
            (br_if $walk (i32.eqz (ref.is_null (local.get $head)))))
        (local.get $sum))

    ;; a number that looks like a reference beside one that is
    (func (export "mixed") (param $x externref) (param $n i32) (result i64) (local $i i64)
        (local.set $i (i64.const 0xfffb000000001000))
        (loop $more
            (local.get $x) (i64.const 0xfff9123456789abc) (drop (call $churn (i32.const 3))) (local.set $i (i64.add (local.get $i))) (drop)
            (if (i32.eqz (call $same (local.get $x) (local.get $x))) (then (unreachable)))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (local.get $i))

    (func (export "table") (param $n i32) (result i32) (local $f (ref null $un)) (local $sum i32)
        (local.set $f (ref.cast (ref $un) (table.get $fs (i32.const 0))))
        (loop $more
            (local.set $sum (i32.add (local.get $sum) (call_ref $un (call $churn (local.get $n)) (local.get $f))))
            (local.set $sum (i32.add (local.get $sum) (call_indirect (type $un) (local.get $n) (i32.const 1))))
            (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))
        (local.get $sum))

    ;; the exception kept for a rethrow while its handler calls out, in frames of their own
    (func $throws (param $x externref) (param $n i32) (result i32)
        (if (i32.eqz (local.get $n)) (then (call $fail (i32.const 5))))
        try (result i32)
            (call $throws (local.get $x) (i32.sub (local.get $n) (i32.const 1)))
        catch $t
            (local.set $x) (drop) (drop (call $churn (i32.const 9))) (throw $t (i32.const 2) (local.get $x))
        catch_all
            (drop (call $churn (i32.const 9))) rethrow 0
        end)
    (func (export "rethrows") (param $x externref) (param $n i32) (result i32)
        try (result i32) (call $throws (local.get $x) (local.get $n)) catch_all (drop (call $churn (i32.const 9))) rethrow 0 end)
    (func (export "throw") (param $x externref) (throw $t (i32.const 1) (local.get $x)))
    (func (export "catches") (param $x externref) (param $n i32) (result i32) (local $e exnref)
        (block $outer (result i32 externref)
            (block $h (result i32 externref exnref)
                (try_table (catch_ref $t $h) (drop (call $throws (local.get $x) (local.get $n))))
                (unreachable))
            (drop (call $churn (i32.const 2)))
            (local.set $e) (local.set $x) (drop)
            (drop (call $churn (i32.const 2)))
            (try_table (catch $t $outer) (throw_ref (local.get $e)))
            (unreachable))
        (local.set $x) (call $same (local.get $x) (local.get $x)) (i32.add))

    ;; into the host and back, with another instance's frames between
    (func (export "deep") (param $n i32) (param $x externref) (result i32)
        (if (result i32) (local.get $n)
            (then (i32.add (call $again (i32.sub (local.get $n) (i32.const 1)) (local.get $x)) (call $same (local.get $x) (local.get $x))))
            (else (call $churn (i32.const 0))))))"#;

/// What a call into WebAssembly holds stays what it is when the host's functions it calls have the heap collected.
#[test]
fn what_a_call_holds_survives_a_collection_under_it() {
    let module = bytes(REFERENCES);
    let text = format!(
        "const module = new WebAssembly.Module({module}); const told = {{ name: 'x' }}; let made = [], turns = 0;
        const churn = v => {{ made = []; for (let i = 0; i < 400; i++) made.push({{ i, s: 'n' + i }}); turns++; return v }};
        const instances = []; let thrower = -1;
        const fail = v => {{ if (thrower < 0) throw new RangeError('from the host ' + v); churn(0); instances[thrower].exports.throw(told) }};
        const again = (n, x) => {{ churn(0); return instances[n % 2].exports.deep(n, x) }};
        for (let i = 0; i < 2; i++) instances.push(new WebAssembly.Instance(module, {{ host: {{ churn, fail, again, same: (x, y) => +(x === y && x === told && x.name === 'x') }} }}));
        const e = instances[0].exports, out = [];
        out.push(e.list(500));
        out.push(e.mixed(told, 500).toString());
        out.push(e.table(250));
        for (const n of [1, 40]) {{ try {{ e.rethrows(told, n) }} catch (x) {{ out.push(x.name + ':' + x.message) }} }}
        out.push(e.deep(16, told));
        for (thrower of [0, 1]) try {{ out.push(e.catches(told, 30)) }} catch (x) {{ out.push(x.constructor === WebAssembly.Exception) }}
        out.push(turns > 2000);
        out.join()"
    );
    for (how, out, collections) in run(&text, &[64 << 10, 256 << 10, 1 << 20]) {
        assert_eq!(out, "125250,-976561794198911184,94125,RangeError:from the host 5,RangeError:from the host 5,16,3,true,true", "{how}");
        assert!(collections > 20, "{how}: {collections}");
    }
}

/// An instance whose function waits for one of another instance, which waits for the host, is where it is then once it goes on.
#[test]
fn an_instance_that_waits_for_another_one_follows_what_moves() {
    let works = bytes(r#"(module (import "host" "churn" (func $churn)) (func (export "work") (param i32) (result i32) (call $churn) (i32.add (local.get 0) (i32.const 1))))"#);
    let waits = bytes(
        r#"(module (import "other" "work" (func $work (param i32) (result i32)))
            (global $kept (export "kept") (mut externref) (ref.null extern)) (global $sum (export "sum") (mut i32) (i32.const 0)) (table $t (export "t") 2 externref)
            (func (export "run") (param $x externref) (param $n i32)
                (loop $more
                    (global.set $sum (i32.add (global.get $sum) (call $work (local.get $n))))
                    (global.set $kept (local.get $x)) (table.set $t (i32.const 1) (local.get $x))
                    (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))"#,
    );
    let text = format!(
        "const a = new WebAssembly.Module({works}), b = new WebAssembly.Module({waits}); let made = [], wrong = 0;
        const churn = () => {{ made = []; for (let i = 0; i < 300; i++) made.push({{ i, s: 'n' + i }}) }};
        for (let round = 0; round < 300; round++) {{
            const other = new WebAssembly.Instance(a, {{ host: {{ churn }} }}).exports, e = new WebAssembly.Instance(b, {{ other }}).exports, x = {{ round }};
            e.run(x, 5);
            wrong += e.sum.value !== 20 || e.kept.value !== x || e.t.get(1) !== x;
        }}
        wrong"
    );
    for (how, wrong, collections) in run(&text, &[64 << 10]) {
        assert_eq!(wrong, "0", "{how}");
        assert!(collections > 100, "{how}: {collections}");
    }
}

/// Machine code reads and writes the words of a module's many globals in place, while collections under the host's functions move them and another instance
/// writes one they share.
#[test]
fn many_globals_are_found_where_they_moved() {
    let kinds = ["i32", "i64", "f32", "f64"];
    let own: Vec<_> = (0..2000)
        .map(|i| match i % 6 {
            4 => format!("(global $g{i} (mut externref) (ref.null extern))"),
            5 => format!("(global $g{i} (mut v128) (v128.const i64x2 {i} 1))"),
            k => format!("(global $g{i} (export \"g{i}\") (mut {0}) ({0}.const {i}))", kinds[k]),
        })
        .collect();
    let adds: Vec<_> = (0..2000)
        .filter(|i| i % 6 < 4 && i % 100 < 6)
        .map(|i| {
            let (k, g) = (kinds[i % 6], format!("(global.get $g{i})"));
            format!("(global.set $g{i} ({k}.add {g} ({k}.const 1)))")
        })
        .collect();
    let (own, adds) = (own.concat(), adds.concat());
    let many = bytes(&format!(
        r#"(module (import "host" "churn" (func $churn)) (import "host" "shared" (global $shared (mut i32))) (import "other" "add" (func $add)) {own}
            (func $adds {adds} (global.set $shared (i32.add (global.get $shared) (i32.const 1))))
            (func (export "run") (param $n i32)
                (loop $more (call $adds) (call $add) (call $churn) (call $adds)
                    (br_if $more (local.tee $n (i32.sub (local.get $n) (i32.const 1)))))))"#
    ));
    let other = bytes(r#"(module (import "host" "shared" (global $shared (mut i32))) (func (export "add") (global.set $shared (i32.add (global.get $shared) (i32.const 1000)))))"#);
    let text = format!(
        "const shared = new WebAssembly.Global({{ value: 'i32', mutable: true }}, 0); let made = [];
        const host = {{ shared, churn: () => {{ made = []; for (let i = 0; i < 300; i++) made.push({{ i, s: 'n' + i }}); shared.value += 1e6 }} }};
        const other = new WebAssembly.Instance(new WebAssembly.Module({other}), {{ host }}).exports;
        const e = new WebAssembly.Instance(new WebAssembly.Module({many}), {{ host, other }}).exports;
        for (let i = 0; i < 60; i++) e.run(5);
        const moved = Object.keys(e).filter((k) => k[0] === 'g').map((k) => Number(e[k].value) - Number(k.slice(1)));
        [shared.value, moved.length, moved.filter((d) => d === 600).length, moved.filter((d) => d === 0).length].join()"
    );
    for (how, got, collections) in run(&text, &[64 << 10]) {
        assert_eq!(got, "300300600,1334,80,1254", "{how}");
        assert!(collections > 20, "{how}: {collections}");
    }
}
