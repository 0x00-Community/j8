//! Experiment: which callbacks are collected in when what makes them, or runs in them, is machine code.
use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;
use std::num::NonZeroUsize;
const THRESHOLD: NonZeroUsize = NonZeroUsize::new(256 << 10).unwrap();
const COLLECTED: &[&str] = &[
    "Reflect.ownKeys(new Proxy({}, { ownKeys() { long(); return ['a', Symbol.iterator]; } }))",
    "Reflect.has(new Proxy({}, { has() { long(); return true; } }), 'a')",
    "'a' in new Proxy({}, { has() { long(); return true; } })",
    "'a' in Object.create(new Proxy({}, { has() { long(); return true; } }))",
    "Reflect.deleteProperty(new Proxy({}, { deleteProperty() { long(); return true; } }), 'a')",
    "delete new Proxy({}, { deleteProperty() { long(); return true; } }).a",
    "Reflect.defineProperty(new Proxy({}, { defineProperty() { long(); return true; } }), 'a', { value: {} })",
    "Object.defineProperty(new Proxy({}, { defineProperty() { long(); return true; } }), 'a', { value: {} })",
    "Reflect.getOwnPropertyDescriptor(new Proxy({}, { getOwnPropertyDescriptor() { long(); return { value: 1, configurable: true }; } }), 'a')",
    "Object.getOwnPropertyDescriptor(new Proxy({}, { getOwnPropertyDescriptor() { long(); return { value: 1, configurable: true }; } }), 'a')",
    "Object.hasOwn(new Proxy({}, { getOwnPropertyDescriptor() { long(); } }), 'a')",
    "Reflect.getPrototypeOf(new Proxy({}, { getPrototypeOf() { long(); return null; } }))",
    "Object.getPrototypeOf(new Proxy({}, { getPrototypeOf() { long(); return null; } }))",
    "Reflect.setPrototypeOf(new Proxy({}, { setPrototypeOf() { long(); return true; } }), null)",
    "Object.setPrototypeOf(new Proxy({}, { setPrototypeOf() { long(); return true; } }), null)",
    "Reflect.isExtensible(new Proxy({}, { isExtensible() { long(); return true; } }))",
    "Object.isExtensible(new Proxy({}, { isExtensible() { long(); return true; } }))",
    "Reflect.preventExtensions(new Proxy({}, { preventExtensions() { long(); return false; } }))",
    "Reflect.get(new Proxy({}, { get() { long(); } }), 'a')",
    "Reflect.set(new Proxy({}, { set() { long(); return true; } }), 'a', 1)",
    "Reflect.get({ get a() { long(); } }, 'a')",
    "Object.keys(new Proxy({}, { ownKeys() { long(); return ['a']; } }))",
    "Object.keys(new Proxy({ a: 1 }, { getOwnPropertyDescriptor(t, k) { long(); return Reflect.getOwnPropertyDescriptor(t, k); } }))",
    "Object.getOwnPropertyNames(new Proxy({}, { ownKeys() { long(); return ['a']; } }))",
    "Object.values({ get a() { long(); return {}; } })",
    "Object.entries(new Proxy({ a: 1 }, { get() { long(); return {}; } }))",
    "Object.assign({}, { get a() { long(); return {}; } })",
    "Object.assign({ set a(v) { long(); } }, { a: {} })",
    "({ ...{ get a() { long(); return {}; } } })",
    "({ ...new Proxy({ a: 1 }, { ownKeys() { long(); return ['a']; } }) })",
    "(() => { const { b, ...rest } = { get a() { long(); return {}; }, b: 1 }; return rest; })()",
    "(() => { for (const k in new Proxy({ a: 1 }, { ownKeys() { long(); return ['a']; } })) return k; })()",
    "Math.max({ valueOf() { long(); return 1; } })",
    "Math.floor({ valueOf() { long(); return 1; } })",
    "parseInt({ toString() { long(); return '1'; } })",
    "parseFloat({ toString() { long(); return '1'; } })",
    "'abc'.charAt({ valueOf() { long(); return 1; } })",
    "'abc'.slice({ valueOf() { long(); return 1; } })",
    "'abc'.indexOf({ toString() { long(); return 'b'; } })",
    "'abc'.includes({ toString() { long(); return 'b'; } })",
    "'a'.padStart({ valueOf() { long(); return 3; } })",
    "'a'.repeat({ valueOf() { long(); return 3; } })",
    "'a'.concat({ toString() { long(); return 'b'; } })",
    "[1, 2, 3].slice({ valueOf() { long(); return 1; } })",
    "[1, 2, 3].at({ valueOf() { long(); return 1; } })",
    "new Date({ valueOf() { long(); return 1; } })",
    "new Map({ [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } })",
    "new Set({ [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } })",
    "Array.from({ [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } })",
    "[...{ [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } }]",
    "(() => { for (const x of { [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } }); })()",
    "Object.fromEntries({ [Symbol.iterator]() { return { next() { long(); return { done: true }; } }; } })",
];
const MORE: &[&str] = &[
    "[1].forEach(() => long())",
    "[1, 2].forEach(() => { long(); })",
    "[1, 2].map(() => long())",
    "[1, 2].reduce(() => long())",
    "[2, 1].sort(() => { long(); return 0; })",
    "'a'.replace(/a/, () => { long(); return 'b'; })",
    "new Promise((r) => { long(); r(); })",
    "({ get a() { long(); return 1; } }).a",
    "({ set a(v) { long(); } }).a = 1",
    "`${{ toString() { long(); return 'a'; } }}`",
    "1 + { valueOf() { long(); return 1; } }",
    "JSON.stringify({ toJSON() { long(); return 1; } })",
    "Reflect.apply(() => long(), null, [])",
    "long()",
    "(() => long())()",
    "long.call(null)",
    "long.apply(null, [])",
    "new (class { constructor() { long(); } })()",
];
#[test]
fn measure() {
    let platform = DefaultPlatform::default();
    for (how, jit) in [("interpreted", None), ("jit 1", Some(Jit::from(1))), ("jit 40", Some(Jit::from(40)))] {
        for wrapped in [false, true] {
            let (mut bad, mut n) = (Vec::new(), 0);
            for case in COLLECTED.iter().chain(MORE).filter(|c| std::env::var("ONLY").map_or(true, |o| c.contains(&o))) {
                n += 1;
                let jit = jit.as_ref().map(|_| Jit::from(if how == "jit 1" { 1 } else { 40 }));
                let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
                let executor = match jit {
                    Some(jit) => Executor::default().with_tier(jit),
                    None => Executor::default(),
                };
                let cx = isolate.create_context(&Builtins);
                let warm = format!(
                    "globalThis.n = 3; globalThis.long = () => {{ for (let i = 0; i < n; i++) new Array(20).fill(i); }};\nglobalThis.f = () => {{ let keep = {{ a: 1 }}; const r = ({case}); return keep.a; }}; for (let i = 0; i < 300; i++) f(); n = 30000; 0"
                );
                executor.eval(&mut isolate, &cx, &Source { text: &warm, file: "warm.js" }).expect("warm");
                let text = if wrapped { String::from("f()") } else { format!("({case})") };
                let before = isolate.gc_cycles();
                let ran = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "collected.js" }).is_ok();
                let cycles = isolate.gc_cycles() - before;
                if !ran || cycles < 5 {
                    bad.push(format!("  {cycles} ran {ran}: {case}"));
                }
            }
            println!("== {how}, called from {}: {} of {n} not collected in\n{}", if wrapped { "a hot function" } else { "the top level" }, bad.len(), bad.join("\n"));
        }
    }
}
