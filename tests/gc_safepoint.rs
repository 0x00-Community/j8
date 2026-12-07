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
        for i in 0..j8framework::Props::INLINE {
            a.put_named(root.into(), &format!("pad{i}"), Value::Undefined, true).unwrap();
        }
        a.put_named(root.into(), "drop_spilled", spilled.into(), true).unwrap();
        assert!(a.delete(root.into(), "drop_inline").unwrap());
        assert!(a.delete(root.into(), "drop_spilled").unwrap());
        (
            a.mc.stash::<ObjectBrand>(root),
            a.mc.weak::<ObjectBrand>(inline),
            a.mc.weak::<ObjectBrand>(spilled),
            a.mc.weak::<ObjectBrand>(kept),
        )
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

fn run(jit: bool) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::default()) } else { Executor::default() };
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

fn run_script(jit: bool) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::default()) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    executor.eval(&mut isolate, &cx, &Source { text: SCRIPT, file: "gc_safepoint.js" }).expect("the script runs");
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
        let (result, collections) = run_script(jit);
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
        let executor = if jit { Executor::default().with_tier(j8jit::Jit::default()) } else { Executor::default() };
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
