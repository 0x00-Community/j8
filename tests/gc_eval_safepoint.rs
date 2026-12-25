//! The `eval` built-in marks the code it runs GC-safe, so a collection may run inside it. That is sound only when every
//! Rust frame beneath it keeps nothing across the call, or holds what it keeps. Page JS can hand `eval` (or a bound `eval`) to a built-in that
//! keeps values in Rust locals while it calls back (sort, Reflect.apply, a JSON.parse reviver, replace, a getter read by
//! JSON.stringify, proxy traps read by Object.keys). Each case here does that with no host native, under a small
//! collection threshold, and checks every value the built-in kept.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

const THRESHOLD: NonZeroUsize = NonZeroUsize::new(256 << 10).unwrap();

/// Shared by every case: `churn` is source text that makes garbage enough to cross the threshold, then yields its tail.
const PRELUDE: &str = r"
var log = [];
const churnSrc = `(() => { let t = []; for (let i = 0; i < 6000; i++) { t.push({ i, s: 'x' + i }); if (t.length > 300) t = []; } return 0; })()`;
const churn = (tail) => `${churnSrc}, ${tail}`;
const rows = (n) => Array.from({ length: n }, (_, i) => ({ i, s: 'v' + i, inner: [i, 'w' + i] }));
const intact = (list, n) => list.length === n && list.every((o, i) => o && o.i === i && o.s === 'v' + i && o.inner[0] === i && o.inner[1] === 'w' + i);
const fail = [];
const expect = (name, ok) => { if (!ok) fail.push(name); };
const settle = () => { for (let k = 0; k < 4; k++) (0, eval)(churnSrc); };
";

const SORT: &str = r"
for (let round = 0; round < 3; round++) {
  const codes = Array.from({ length: 24 }, (_, i) => churn(`${i} * 0`));
  const mixed = [];
  for (let i = 0; i < 24; i++) { mixed.push(codes[i]); mixed.push({ i, s: 'v' + i, inner: [i, 'w' + i], valueOf() { return 0; } }); }
  mixed.sort(eval);
  settle();
  expect('sort ' + round, mixed.length === 48 && mixed.every((v, j) => j % 2 === 0 ? v === codes[j / 2] : v.i === (j - 1) / 2 && v.s === 'v' + v.i && v.inner[1] === 'w' + v.i));
}
";

const REFLECT_APPLY: &str = r"
for (let round = 0; round < 6; round++) {
  const r = rows(48);
  const out = Reflect.apply(eval, null, [churn(`'done' + ${round}`)]);
  settle();
  expect('Reflect.apply ' + round, out === 'done' + round && intact(r, 48));
}
";

const REFLECT_SORT: &str = r"
for (let round = 0; round < 3; round++) {
  const codes = Array.from({ length: 24 }, (_, i) => churn(`${i} * 0`));
  const mixed = [];
  for (let i = 0; i < 24; i++) { mixed.push(codes[i]); mixed.push({ i, s: 'v' + i, inner: [i, 'w' + i], valueOf() { return 0; } }); }
  Reflect.apply(Array.prototype.sort, mixed, [eval]);
  settle();
  expect('Reflect.apply sort ' + round, mixed.length === 48 && mixed.every((v, j) => j % 2 === 0 ? v === codes[j / 2] : v.i === (j - 1) / 2 && v.s === 'v' + v.i));
}
";

const REVIVER: &str = r"
for (let round = 0; round < 3; round++) {
  log = [];
  const tree = {};
  for (let i = 0; i < 12; i++) tree[churn(`log.push(${i}), ${i}`)] = [[i, 'w' + i], [i + 1, 'x' + i], { [churn(`log.push(${100 + i}), 'n${i}'`)]: [i] }];
  const text = JSON.stringify(tree);
  const out = JSON.parse(text, eval);
  settle();
  const want = [];
  for (let i = 0; i < 12; i++) want.push(100 + i, i);
  expect('reviver ' + round, out === undefined && log.join() === want.join());
}
";

const REPLACE: &str = r"
for (let round = 0; round < 3; round++) {
  const s = Array.from({ length: 16 }, (_, i) => churn(`${i}`)).join('|');
  const out = s.replace(/[^|]+/g, eval);
  settle();
  expect('replace ' + round, out === Array.from({ length: 16 }, (_, i) => i).join('|'));
}
";

const GETTER: &str = r"
for (let round = 0; round < 3; round++) {
  const r = rows(48);
  const o = {};
  Object.defineProperty(o, 'x', { get: eval.bind(null, churn('7')) });
  const v = o.x;
  settle();
  expect('getter ' + round, v === 7 && intact(r, 48));
}
";

const GETTER_STRINGIFY: &str = r"
for (let round = 0; round < 3; round++) {
  const objs = Array.from({ length: 12 }, (_, i) => Object.defineProperty({ i, s: 'v' + i }, 'g', { enumerable: true, get: eval.bind(null, churn(`'g${i}'`)) }));
  const text = JSON.stringify(objs);
  settle();
  const want = JSON.stringify(Array.from({ length: 12 }, (_, i) => ({ i, s: 'v' + i, g: 'g' + i })));
  expect('getter via JSON.stringify ' + round, text === want);
}
";

const PROXY: &str = r"
for (let round = 0; round < 3; round++) {
  const r = rows(48);
  const p = new Proxy({}, { get: eval.bind(null, churn('5')) });
  const v = p.anything;
  settle();
  expect('proxy get ' + round, v === 5 && intact(r, 48));
}
";

const PROXY_KEYS: &str = r"
for (let round = 0; round < 3; round++) {
  const keys = Array.from({ length: 12 }, (_, i) => 'k' + i);
  const q = new Proxy({}, {
    ownKeys: eval.bind(null, churn(JSON.stringify(keys))),
    getOwnPropertyDescriptor: eval.bind(null, churn('({ value: 1, enumerable: true, configurable: true })')),
  });
  const seen = Object.keys(q);
  settle();
  expect('proxy via Object.keys ' + round, seen.join() === keys.join());
}
";

const DIRECT: &str = r"
for (let round = 0; round < 3; round++) {
  const r = rows(48);
  const e = eval;
  const a = eval(churn('1'));
  const b = (0, eval)(churn('2'));
  const c = e(churn('3'));
  const d = eval.call(null, churn('4'));
  const f = eval.apply(null, [churn('5')]);
  const g = eval.bind(null, churn('6'))();
  settle();
  expect('direct ' + round, a === 1 && b === 2 && c === 3 && d === 4 && f === 5 && g === 6 && intact(r, 48));
}
";

/// The same calls from inside a function, so the JIT compiles the code that calls `eval`.
const DIRECT_IN_FUNCTION: &str = r"
function calls(round) {
  const r = rows(48);
  const e = eval;
  const a = eval(churn('1'));
  const b = (0, eval)(churn('2'));
  const c = e(churn('3'));
  const d = eval.call(null, churn('4'));
  const f = eval.apply(null, [churn('5')]);
  const g = eval.bind(null, churn('6'))();
  settle();
  return a === 1 && b === 2 && c === 3 && d === 4 && f === 5 && g === 6 && intact(r, 48);
}
for (let round = 0; round < 4; round++) expect('direct in a function ' + round, calls(round));
";

fn run(jit: bool, body: &str) -> (String, u64) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    let text = format!("{PRELUDE}\n{body}\nfail.length === 0 ? 'ok' : 'lost: ' + fail.join('; ')");
    let before = isolate.gc_cycles();
    let r = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "gc_eval_safepoint.js" });
    let collections = isolate.gc_cycles() - before;
    let r = r.unwrap_or_else(|e| {
        let thrown = isolate.enter(&cx, &executor, |a| {
            let v = a.take_exception();
            a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s))
        });
        panic!("jit {jit}: the script threw {e:?}: {thrown}")
    });
    let text = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("ToString"))
    });
    (text, collections)
}

fn check(jit: bool, body: &str) {
    let (text, collections) = run(jit, body);
    assert!(collections > 0, "jit {jit}: no collection ran, so the case proves nothing");
    assert_eq!(text, "ok", "jit {jit}");
}

#[test]
fn eval_as_a_sort_comparator() {
    check(false, SORT);
}

#[test]
fn eval_as_a_sort_comparator_compiled() {
    check(true, SORT);
}

#[test]
fn eval_through_reflect_apply() {
    check(false, REFLECT_APPLY);
}

#[test]
fn eval_through_reflect_apply_compiled() {
    check(true, REFLECT_APPLY);
}

#[test]
fn eval_as_a_comparator_of_sort_through_reflect_apply() {
    check(false, REFLECT_SORT);
}

#[test]
fn eval_as_a_comparator_of_sort_through_reflect_apply_compiled() {
    check(true, REFLECT_SORT);
}

#[test]
fn eval_as_a_json_reviver() {
    check(false, REVIVER);
}

#[test]
fn eval_as_a_json_reviver_compiled() {
    check(true, REVIVER);
}

#[test]
fn eval_as_a_replacer() {
    check(false, REPLACE);
}

#[test]
fn eval_as_a_replacer_compiled() {
    check(true, REPLACE);
}

#[test]
fn bound_eval_as_a_getter() {
    check(false, GETTER);
}

#[test]
fn bound_eval_as_a_getter_compiled() {
    check(true, GETTER);
}

#[test]
fn bound_eval_as_a_getter_read_by_json_stringify() {
    check(false, GETTER_STRINGIFY);
}

#[test]
fn bound_eval_as_a_getter_read_by_json_stringify_compiled() {
    check(true, GETTER_STRINGIFY);
}

#[test]
fn bound_eval_as_a_proxy_get_trap() {
    check(false, PROXY);
}

#[test]
fn bound_eval_as_a_proxy_get_trap_compiled() {
    check(true, PROXY);
}

#[test]
fn bound_eval_as_proxy_traps_read_by_object_keys() {
    check(false, PROXY_KEYS);
}

#[test]
fn bound_eval_as_proxy_traps_read_by_object_keys_compiled() {
    check(true, PROXY_KEYS);
}

#[test]
fn eval_called_from_bytecode() {
    check(false, DIRECT);
}

#[test]
fn eval_called_from_bytecode_compiled() {
    check(true, DIRECT);
}

#[test]
fn eval_called_from_a_function() {
    check(false, DIRECT_IN_FUNCTION);
}

#[test]
fn eval_called_from_a_function_compiled() {
    check(true, DIRECT_IN_FUNCTION);
}
