use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CodeKind, CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

j8framework::paragc::brand!(ObjectBrand = for<'heap, 'scope> j8framework::Object<'scope>);

#[test]
fn dictionary_properties_release_fast_slots_after_conversion() {
    use j8framework::Value;

    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let (held, inline, spilled, kept) = isolate.enter(&cx, &executor, |a| {
        let root = a.object();
        let inline = a.object();
        let spilled = a.object();
        let kept = a.object();
        a.put_named(root.into(), "drop_inline", inline.into(), true).unwrap();
        a.put_named(root.into(), "keep", kept.into(), true).unwrap();
        for i in 0..j8framework::Layout::INLINE_PROPS {
            a.put_named(root.into(), &format!("pad{i}"), Value::Undefined, true).unwrap();
        }
        a.put_named(root.into(), "drop_spilled", spilled.into(), true).unwrap();
        assert!(a.delete(root.into(), "drop_inline").unwrap());
        assert!(a.delete(root.into(), "drop_spilled").unwrap());
        (a.mc.stash::<ObjectBrand>(root), a.mc.weak::<ObjectBrand>(inline), a.mc.weak::<ObjectBrand>(spilled), a.mc.weak::<ObjectBrand>(kept))
    });
    isolate.collect();
    isolate.enter(&cx, &executor, |a| {
        let root = a.mc.fetch(&held);
        assert!(a.mc.upgrade(&inline).is_none());
        assert!(a.mc.upgrade(&spilled).is_none());
        let kept = a.mc.upgrade(&kept).expect("the dictionary still roots its live properties");
        assert_eq!(a.get_named(root.into(), "keep").unwrap(), kept.into());
    });
}

const THRESHOLD: NonZeroUsize = NonZeroUsize::new(256 << 10).unwrap();
const MIN_COLLECTIONS: u64 = 3;

const MODULE: &str = "
let head = null;
for (let i = 0; i < 200000; i++) {
  const garbage = { a: [i, i + 1], s: 'x' + i };
  if (garbage.a[1] !== i + 1) throw new Error('garbage changed');
  if (i % 100 === 0) head = { v: i, next: head, tag: 'n' + i };
}
let sum = 0, n = 0;
for (let p = head; p; p = p.next) {
  if (p.tag !== 'n' + p.v) throw new Error('bad node ' + p.v);
  sum += p.v;
  n++;
}
globalThis.result = n + ':' + sum;
";

const EXPECTED: &str = "2000:199900000";

const SCRIPT: &str = "
let sink = [];
function render(n) {
  const kids = [];
  for (let i = 0; i < 50; i++) kids.push({ type: 'div', props: { key: n + ':' + i, children: [String(i)] } });
  return kids.map((k) => ({ ...k, rendered: true }));
}
let total = 0;
for (let r = 0; r < 4000; r++) { sink = render(r); total += sink.length; }
var result = total + ':' + sink[49].props.key;
";

const SCRIPT_EXPECTED: &str = "200000:3999:49";

fn tier<'a>(jit: bool) -> Executor<'a> {
    if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() }
}

fn run(jit: bool) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = tier(jit);
    let cx = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    executor.eval_module(&mut isolate, &cx, &Source { text: MODULE, file: "gc_safepoint.mjs" }).expect("the module runs");
    let collections = isolate.gc_cycles() - before;
    let result = executor.eval(&mut isolate, &cx, &Source { text: "result", file: "result.js" }).expect("the result");
    let text = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&result);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    (text, collections)
}

#[test]
fn a_module_body_is_collected_while_it_runs() {
    for jit in [false, true] {
        let (result, collections) = run(jit);
        assert_eq!(result, EXPECTED, "jit {jit}");
        assert!(collections >= MIN_COLLECTIONS, "jit {jit}: only {collections} collections, so none ran inside the module body");
    }
}

fn run_script(jit: bool, script: &str) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = tier(jit);
    let cx = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    executor.eval(&mut isolate, &cx, &Source { text: script, file: "gc_safepoint.js" }).expect("the script runs");
    let collections = isolate.gc_cycles() - before;
    let result = executor.eval(&mut isolate, &cx, &Source { text: "result", file: "result.js" }).expect("the result");
    let text = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&result);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    (text, collections)
}

#[test]
fn a_script_survives_collections_while_it_runs() {
    for jit in [false, true] {
        let (result, collections) = run_script(jit, SCRIPT);
        assert_eq!(result, SCRIPT_EXPECTED, "jit {jit}");
        assert!(collections >= MIN_COLLECTIONS, "jit {jit}: only {collections} collections during script evaluation");
    }
}

const MAP_MODULE: &str = "
const rows = Array.from({ length: 20000 }, (_, i) => i);
const out = rows.map((r) => {
  const kids = [];
  for (let i = 0; i < 20; i++) kids.push({ key: r + ':' + i, children: [String(i)] });
  return kids[19].key;
});
globalThis.result = out.length + ':' + out[19999] + ':' + out.filter((k, i) => k === i + ':19').length;
";

const MAP_EXPECTED: &str = "20000:19999:19:20000";

#[test]
fn a_map_callback_is_collected_while_it_runs() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
        let executor = tier(jit);
        let cx = isolate.create_context(&Builtins);
        let before = isolate.gc_cycles();
        executor.eval_module(&mut isolate, &cx, &Source { text: MAP_MODULE, file: "map.mjs" }).expect("the module runs");
        let collections = isolate.gc_cycles() - before;
        let result = executor.eval(&mut isolate, &cx, &Source { text: "result", file: "result.js" }).expect("the result");
        let text = isolate.enter(&cx, &executor, |a| {
            let v = a.local(&result);
            String::from(&**a.to_string(v).expect("ToString"))
        });
        assert_eq!(text, MAP_EXPECTED, "jit {jit}");
        if !jit {
            assert!(collections >= MIN_COLLECTIONS, "only {collections} collections, so none ran inside the callbacks");
        }
    }
}

fn eval_from_rust(safe: bool) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    isolate.enter(&cx, &executor, |a| {
        let r = if safe { a.eval_code_safe(SCRIPT, CodeKind::Script) } else { a.eval_code(SCRIPT, CodeKind::Script) };
        r.map(drop).expect("the script runs");
    });
    let collections = isolate.gc_cycles() - before;
    let result = executor.eval(&mut isolate, &cx, &Source { text: "result", file: "result.js" }).expect("the result");
    let text = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&result);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    (text, collections)
}

#[test]
fn a_script_evaluated_safely_from_rust_is_collected_while_it_runs() {
    let (result, collections) = eval_from_rust(true);
    assert_eq!(result, SCRIPT_EXPECTED);
    assert!(collections >= MIN_COLLECTIONS, "only {collections} collections, so none ran inside the script");
    let (result, collections) = eval_from_rust(false);
    assert_eq!(result, SCRIPT_EXPECTED);
    assert!(collections < MIN_COLLECTIONS, "eval_code is no safe point: {collections} collections inside the script");
}

#[test]
fn a_safe_script_that_fails_before_it_runs_leaves_no_safe_mark() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let make = format!("function Make() {{ {SCRIPT} }}");
    executor.eval(&mut isolate, &cx, &Source { text: &make, file: "make.js" }).expect("Make is defined");
    let before = isolate.gc_cycles();
    isolate.enter(&cx, &executor, |a| {
        assert!(a.eval_code_safe("let NaN = 2", CodeKind::Script).is_err(), "NaN is a global that cannot be redeclared");
        _ = a.take_exception();
        let make = a.get_named(a.context.global.into(), "Make").expect("Make");
        a.construct(make, &[], make).map(drop).expect("Make runs");
    });
    let collections = isolate.gc_cycles() - before;
    assert!(collections < MIN_COLLECTIONS, "the failed eval_code_safe made the next construct a safe point: {collections} collections");
}

#[test]
fn integer_keys_of_an_ordinary_object_are_read_and_written_without_garbage() {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = Executor::default();
    let cx = isolate.create_context(&Builtins);
    let setup = "var o = {}; for (let i = 0; i < 100; i++) Object.defineProperty(o, i, { value: {}, enumerable: true, writable: true }); var el = o[50];";
    executor.eval(&mut isolate, &cx, &Source { text: setup, file: "setup.js" }).expect("setup");
    let before = isolate.gc_cycles();
    let text = "var found = 0; for (let i = 0; i < 20000; i++) { for (let j = 0; j < 100; j++) if (o[j] === el) { found++; break; } o[i % 100] = o[i % 100]; } found";
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "keys.js" }).expect("the loop runs");
    let collections = isolate.gc_cycles() - before;
    let found = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    assert_eq!(found, "20000");
    assert!(collections < MIN_COLLECTIONS, "2 M keyed reads made garbage: {collections} collections");
}

/// A native like an embedder's `<script>` runner: it evaluates a classic script with `eval_code_safe`, which is sound
/// only when every Rust frame beneath it keeps nothing across the call.
fn script_runner<'s>(a: &mut j8framework::Scope<'s, '_>, _: j8framework::Value<'s>, args: &[j8framework::Value<'s>]) -> Result<j8framework::Value<'s>, j8framework::Error> {
    let source = args.first().copied().unwrap_or_default();
    let source = String::from(&**a.to_string(source)?);
    a.eval_code_safe(&source, CodeKind::Script)
}

#[expect(clippy::unnecessary_wraps, reason = "the shape of a native function")]
fn generation<'s>(a: &mut j8framework::Scope<'s, '_>, _: j8framework::Value<'s>, _: &[j8framework::Value<'s>]) -> Result<j8framework::Value<'s>, j8framework::Error> {
    #[expect(clippy::cast_precision_loss, reason = "a test counter")]
    Ok(j8framework::Value::Number(a.mc.generation() as f64))
}

/// Garbage enough to cross the threshold several times, and the script's own result.
const CHURN: &str = "(() => { let t = []; for (let i = 0; i < 20000; i++) { t.push({ i, s: 'x' + i }); if (t.length > 500) t = []; } return 0; })()";

/// Every way JS can reach a native: from bytecode or from a built-in that holds what it keeps across the call, where a
/// collection may run; and through built-ins whose Rust frames keep values across a plain call, where it must wait (a
/// collection there would leave them pointing at moved objects). Each case checks what it keeps.
const REACH: &str = r"
const rows = (n = 48) => Array.from({ length: n }, (_, i) => ({ i, s: 'v' + i }));
const intact = (list, n = 48) => list.length === n && list.every((o, i) => o && o.i === i && o.s === 'v' + i);
const checks = {};
const run = (name, f) => {
    const g0 = generation();
    const ok = f();
    checks[name] = ok + ':' + (generation() - g0 > 2 ? 'collected' : 'held');
};
const churn = runScript.bind(null, CHURN);
run('direct', () => { const r = rows(); runScript(CHURN); return intact(r); });
run('call', () => { const r = rows(); runScript.call(null, CHURN); return intact(r); });
run('apply', () => { const r = rows(); runScript.apply(null, [CHURN]); return intact(r); });
run('bound', () => { const r = rows(); churn(); return intact(r); });
run('map', () => { const r = rows(8); const out = r.map(() => churn()); return intact(r, 8) && out.length === 8; });
run('map-native', () => { const r = rows(8); const out = r.map(churn); return intact(r, 8) && out.length === 8 && out.every((v) => v === 0); });
run('forEach-native', () => { const r = rows(8); r.forEach(churn); return intact(r, 8); });
run('filter-native', () => { const r = rows(8); return r.filter(churn).length === 0 && intact(r, 8); });
run('some-native', () => { const r = rows(8); return r.some(churn) === false && intact(r, 8); });
run('every-native', () => { const r = rows(8); return r.every(churn) === false && intact(r, 8); });
run('Reflect.apply', () => { const r = rows(); Reflect.apply(runScript, null, [CHURN]); return intact(r); });
run('Reflect.apply-map', () => { const r = rows(8); const out = Reflect.apply(Array.prototype.map, r, [churn]); return intact(r, 8) && out.length === 8; });
run('sort', () => { const r = rows(8); r.sort(churn); return intact(r, 8); });
run('sort-forEach', () => { const r = rows(); const many = Array.from({ length: 200 }, (_, i) => i); r.sort(Array.prototype.forEach.bind(many, () => { const t = []; for (let j = 0; j < 200; j++) t.push({ j }); })); return intact(r); });
run('reviver', () => { const text = JSON.stringify({ a: rows(4), b: { c: rows(4) } }); const back = JSON.parse(text, function (k, v) { churn(); return v; }); return intact(back.a, 4) && intact(back.b.c, 4); });
run('reviver-native', () => { const parsed = JSON.parse(JSON.stringify(rows(4)), runScript.bind(null, CHURN + '; undefined')); return parsed === undefined; });
run('replace', () => { const r = rows(); const s = 'abcdefgh'.replace(/./g, churn); return intact(r) && s === '0'.repeat(8); });
run('getter', () => { const r = rows(); const o = {}; Object.defineProperty(o, 'x', { get: churn }); return o.x === 0 && intact(r); });
run('proxy', () => { const r = rows(); const p = new Proxy({}, { get: churn }); return p.anything === 0 && intact(r); });
run('toJSON', () => { const r = rows(4); return JSON.stringify({ a: r, b: { toJSON: churn }, c: r }) === JSON.stringify({ a: r, b: 0, c: r }) && intact(r, 4); });
run('valueOf', () => { const r = rows(); return 'n' + { valueOf: churn } === 'n0' && intact(r); });
run('ownKeys', () => { const r = rows(); return Object.keys(new Proxy(r, { ownKeys(t) { churn(); return Reflect.ownKeys(t); } })).length === 48 && intact(r); });
run('Math.max', () => { const r = rows(); return Math.max({ valueOf: churn }, r.length) === 48 && intact(r); });
run('groupBy', () => { const r = rows(); return Object.keys(Object.groupBy([1], churn)).length === 1 && intact(r); });
run('toFixed', () => { const r = rows(); return (1).toFixed({ valueOf: churn }) === '1' && intact(r); });
globalThis.promised = rows();
globalThis.promiseG0 = generation();
Promise.resolve().then(churn).then((v) => { globalThis.promiseCheck = (v === 0 && intact(promised)) + ':' + (generation() - promiseG0 > 2 ? 'collected' : 'held'); });
Object.entries(checks).map(([name, seen]) => name + '=' + seen).join(';')
";

#[test]
fn a_native_that_collects_does_so_unless_what_calls_it_keeps_values() {
    for jit in [false, true] {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(64)) } else { Executor::default() };
        let cx = isolate.create_context(&Builtins);
        isolate.enter(&cx, &executor, |a| {
            let global = a.context.global;
            for (name, f, length) in [("runScript", script_runner as j8framework::NativeFn, 1), ("generation", generation, 0)] {
                let native = a.context.named_native(a.mc, f, name, length);
                a.set_named(global.into(), name, native.into()).expect("the native is set");
            }
            let churn = a.string(CHURN);
            a.set_named(global.into(), "CHURN", churn.into()).expect("CHURN is set");
        });
        let mut text = String::new();
        for script in [REACH, "'promise=' + promiseCheck"] {
            let r = executor.eval(&mut isolate, &cx, &Source { text: script, file: "reach.js" }).expect("the checks run");
            let part = isolate.enter(&cx, &executor, |a| {
                let v = a.local(&r);
                String::from(&**a.to_string(v).expect("ToString"))
            });
            text = if text.is_empty() { part } else { format!("{text};{part}") };
        }
        let checks: std::collections::BTreeMap<&str, &str> = text.split(';').filter_map(|pair| pair.split_once('=')).collect();
        for (name, seen) in &checks {
            assert!(seen.starts_with("true:"), "jit {jit}: {name} lost a value it kept ({text})");
        }
        assert_eq!(checks.len(), 26, "jit {jit}: every check ran ({text})");
        if jit {
            continue;
        }
        let held = ["toFixed"];
        for (name, seen) in &checks {
            let want = if held.contains(name) { "true:held" } else { "true:collected" };
            assert_eq!(*seen, want, "{name}: a collection runs in a callback unless the built-in keeps values across it ({text})");
        }
    }
}

/// Young objects stored in old ones, with globals read and written around each store.
const STORES: &str = "
var g = 0, wrong = 0, result = '';
(function () {
  const old = [];
  for (let i = 0; i < 1000; i++) old.push({ f: null, n: -1 });
  for (let i = 0; i < 400000; i++) {
    const o = old[i % 1000];
    if (o.f !== null && (o.f.v !== i - 1000 || o.f.w.v !== i - 1000)) wrong++;
    g = i;
    o.f = { v: g, w: { v: i } };
    o.n = g;
    if (g !== i || o.n !== i) wrong++;
    g = o.f;
    if (g.v !== i) wrong++;
  }
  let sum = 0;
  for (const o of old) sum += o.f.v + o.f.w.v + o.n;
  result = wrong + ':' + sum;
})();
";

const STORES_EXPECTED: &str = "0:1198498500";

#[test]
fn objects_stored_in_old_ones_survive_and_globals_stay_true() {
    for jit in [false, true] {
        let (result, collections) = run_script(jit, STORES);
        assert_eq!(result, STORES_EXPECTED, "jit {jit}");
        assert!(collections >= MIN_COLLECTIONS, "jit {jit}: only {collections} collections");
    }
}
