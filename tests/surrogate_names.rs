//! Property names are any string of UTF-16 units: names with different lone surrogates are different names, and every way a
//! name takes through the engine gives its units back.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

/// Before every case: `N` holds names that show as the same text or could stand for one another inside the engine (two high
/// halves, a low half, a lone half in text, U+FFFD, and the private-use characters that stand for the two high halves), `u`
/// gives the units of a string and `same` whether two lists of strings are one.
const PRELUDE: &str = r"
    const N = ['\ud800', '\udbff', '\udc00', 'a\ud800b', 'a\udbffb', '\ufffd', '\u{10F800}', '\u{10FBFF}', '\udc00\ud800', '😀', '\ue000'];
    const u = s => Array.from({ length: s.length }, (_, i) => s.charCodeAt(i).toString(16)).join('.');
    const same = (a, b) => a.map(u).join() === b.map(u).join();
    const all = () => { const o = {}; N.forEach((n, i) => { o[n] = i; }); return o; };
";

const CASES: &[(&str, &str)] = &[
    // get, set, has, delete
    ("(() => { const o = {}; o['\\ud800'] = 1; return [o['\\udbff'], o['\\ufffd'], '\\udbff' in o, '\\ud800' in o, o['\\ud800']].map(String).join(); })()", "undefined,undefined,false,true,1"),
    ("(() => { const o = all(); return N.every((n, i) => o[n] === i && Object.hasOwn(o, n) && Reflect.get(o, n) === i); })()", "true"),
    ("(() => { const o = all(); delete o[N[0]]; return N.map(n => n in o).join(); })()", "false,true,true,true,true,true,true,true,true,true,true"),
    ("(() => { const a = []; N.forEach((n, i) => { a[n] = i; }); return a.length === 0 && same(Object.keys(a), N) && N.every((n, i) => a[n] === i); })()", "true"),
    // names stay names in an object with many of them, which are found through an index, and after deletions
    (
        "(() => { const o = {}; for (let i = 0; i < 0x800; i++) o[String.fromCharCode(0xd800 + i)] = i; \
         for (let i = 0; i < 0x800; i += 2) delete o[String.fromCharCode(0xd800 + i)]; let ok = Object.keys(o).length === 0x400; \
         for (let i = 0; i < 0x800; i++) ok &&= o[String.fromCharCode(0xd800 + i)] === (i % 2 ? i : undefined); return ok; })()",
        "true",
    ),
    // listing
    ("same(Object.keys(all()), N)", "true"),
    ("same(Reflect.ownKeys(all()), N) && same(Object.getOwnPropertyNames(all()), N)", "true"),
    ("(() => { const seen = []; for (const k in all()) seen.push(k); return same(seen, N); })()", "true"),
    ("(() => { const o = Object.create({ '\\ud800': 1, x: 1 }); o['\\udbff'] = 1; const seen = []; for (const k in o) seen.push(u(k)); return seen.join(); })()", "dbff,d800,78"),
    ("same(Object.entries(all()).map(e => e[0]), N) && Object.values(all()).join() === N.map((_, i) => i).join()", "true"),
    ("same(Object.keys(Object.getOwnPropertyDescriptors(all())), N)", "true"),
    ("same(Object.keys(Object.fromEntries(N.map(n => [n, 1]))), N) && same(Object.keys(Object.assign({}, all())), N) && same(Object.keys({ ...all() }), N)", "true"),
    ("same(Object.keys(Object.groupBy(N, n => n)), N) && Map.groupBy(N, n => n).size === N.length", "true"),
    ("(() => { const { '\\ud800': a, ...rest } = all(); return a === 0 && same(Object.keys(rest), N.slice(1)); })()", "true"),
    ("(() => { const o = Object.freeze(all()); return Object.isFrozen(o) && N.every(n => !Object.getOwnPropertyDescriptor(o, n).writable); })()", "true"),
    // literals, classes and the names of functions
    (
        "(() => { const o = { '\\ud800': 1, '\\udbff': 2, '\\u{10F800}': 3, 'x\\ud800': 4 }; return same(Object.keys(o), ['\\ud800', '\\udbff', '\\u{10F800}', 'x\\ud800']) && o['\\udbff'] === 2 && o['\\u{10F800}'] === 3; })()",
        "true",
    ),
    (
        "(() => { const o = { '\\ud800'() {}, get '\\udbff'() { return 5; }, '\\udc00': function () {}, '\\udc01': () => 1 }; \
         return [o['\\ud800'].name, Object.getOwnPropertyDescriptor(o, '\\udbff').get.name, o['\\udc00'].name, o['\\udc01'].name].map(u).join() + '|' + o['\\udbff']; })()",
        "d800,67.65.74.20.dbff,dc00,dc01|5",
    ),
    (
        "(() => { class C { '\\ud800' = 1; '\\udbff' = 2; static '\\udc00' = 3; '\\udc01'() { return 4; } static '\\udc02'() {} get '\\udc03'() { return 6; } } \
         const c = new C(); return [same(Object.keys(c), ['\\ud800', '\\udbff']), c['\\ud800'], c['\\udbff'], C['\\udc00'], c['\\udc01'](), u(C['\\udc02'].name), c['\\udc03'], u(c['\\udc01'].bind().name)].join('|'); })()",
        "true|1|2|3|4|dc02|6|62.6f.75.6e.64.20.dc01",
    ),
    ("(() => { class A { get '\\ud800'() { return 1; } get '\\udbff'() { return 2; } } class B extends A { get '\\ud800'() { return super['\\udbff']; } } return new B()['\\ud800']; })()", "2"),
    ("(() => { const v = eval(\"({ '\" + '\\ud800' + \"': 1, '\" + '\\udbff' + \"': '\" + '\\udc00' + \"' })\"); return Object.keys(v).map(u).join() + '|' + u(v['\\udbff']); })()", "d800,dbff|dc00"),
    // long text with characters of every length, as a name and out of one
    (
        "(() => { const long = '中é😀a'.repeat(100), own = long + '\\u{10F800}'; const o = JSON.parse(`{\"${long}\": 1, \"${own}\": 2}`); \
         return same(Object.keys(o), [long, own]) && Object.keys(o).map(k => k.length).join() === '500,502' && o[long] + o[own] === 3; })()",
        "true",
    ),
    // proxies and Reflect hand the same strings over
    (
        "(() => { const seen = []; const p = new Proxy({}, { get(t, k) { seen.push(u(k)); }, has(t, k) { seen.push(u(k)); return false; }, set(t, k) { seen.push(u(k)); return true; }, \
         deleteProperty(t, k) { seen.push(u(k)); return true; }, defineProperty(t, k) { seen.push(u(k)); return true; }, getOwnPropertyDescriptor(t, k) { seen.push(u(k)); } }); \
         const k = '\\ud800'; p[k]; k in p; p[k] = 1; delete p[k]; Object.defineProperty(p, k, {}); Object.getOwnPropertyDescriptor(p, k); return seen.join(); })()",
        "d800,d800,d800,d800,d800,d800",
    ),
    ("same(Reflect.ownKeys(new Proxy({}, { ownKeys: () => N })), N)", "true"),
    ("(() => { try { Reflect.ownKeys(new Proxy({}, { ownKeys: () => ['\\ud800', '\\ud800'] })); } catch (e) { return e.name; } })()", "TypeError"),
    // JSON: text with a half in it, escaped or not, and a pair of one of each
    ("same(Object.keys(JSON.parse('{\"\\\\ud800\":1,\"\\\\udbff\":2,\"\\\\ud83d\\\\ude00\":3,\"\\\\ufffd\":4}')), ['\\ud800', '\\udbff', '😀', '\\ufffd'])", "true"),
    ("same(Object.keys(JSON.parse('{' + N.reduce((t, n) => t + '\"' + n + '\":1,', '') + '\"end\":1}')), [...N, 'end'])", "true"),
    ("Object.keys(JSON.parse('{\"\\\\ud83d\\ude00\":1,\"\\ud83d\\\\ude01\":1}')).map(u).join()", "d83d.de00,d83d.de01"),
    ("same(JSON.parse('[\"\\\\ud800\",\"\\udbff\",\"\\\\udbff\\\\udfff\",\"x\\\\udc00\\\\n\"]'), ['\\ud800', '\\udbff', '\\u{10FFFF}', 'x\\udc00\\n'])", "true"),
    ("JSON.stringify({ '\\ud800': 1, a: { '\\udbff': 2 } })", "{\"\\ud800\":1,\"a\":{\"\\udbff\":2}}"),
    ("JSON.stringify(all()) === '{' + N.map((n, i) => JSON.stringify(n) + ':' + i).join() + '}' && same(Object.keys(JSON.parse(JSON.stringify(all()))), N)", "true"),
    ("JSON.stringify(Object.assign(Object.create(null), all()), ['\\udbff', '\\ud800', '\\ud800'])", "{\"\\udbff\":1,\"\\ud800\":0}"),
    (
        "(() => { const seen = []; JSON.stringify({ '\\ud800': { toJSON(k) { seen.push(u(k)); return 1; } } }, (k, v) => { seen.push(u(k)); return v; }); JSON.parse('{\"\\\\udbff\":1}', (k, v) => { seen.push(u(k)); return v; }); return seen.join(); })()",
        ",d800,d800,dbff,",
    ),
    ("JSON.stringify(Array.from({ length: 70000 }, (_, i) => i === 5 ? '\\ud800' : 'x')).slice(21, 32)", "\"\\ud800\",\"x"),
    // maps, sets and symbols
    ("(() => { const m = new Map(N.map((n, i) => [n, i])); return m.size === N.length && N.every((n, i) => m.get(n) === i) && new Set([...N, ...N]).size === N.length; })()", "true"),
    ("Symbol.for('\\ud800') === Symbol.for('\\udbff')", "false"),
    (
        "[Symbol('\\ud800').description, Symbol.for('\\udbff').description, Symbol.keyFor(Symbol.for('\\udbff')), Symbol('\\ud800').toString()].map(u).join()",
        "d800,dbff,dbff,53.79.6d.62.6f.6c.28.d800.29",
    ),
    ("'abc'.replace(/(?<x>b)/, '[$<\\ud800>$<x>]')", "a[b]c"),
    // text to read shows them as U+FFFD
    ("(() => { 'use strict'; try { Object.freeze(all())['\\ud800'] = 1; } catch (e) { return e.message; } })()", "Cannot assign to read only property '\u{fffd}' of object '#<Object>'"),
    ("(() => { try { null['\\ud800']; } catch (e) { return e.message; } })()", "Cannot read properties of null (reading '\u{fffd}')"),
];

/// One place in a loop long enough to be compiled, with names of one shape and of many.
const HOT: &[(&str, &str)] = &[
    ("(() => { const o = all(); const f = (o, k) => o[k]; let t = 0; for (let i = 0; i < 60000; i++) t += f(o, N[i % 11]); return t; })()", "299985"),
    (
        "(() => { const o = { '\\ud800': 1, '\\udbff': 2, '\\u{10F800}': 4 }; const f = o => o['\\ud800'] + o['\\udbff'] + o['\\u{10F800}']; let t = 0; for (let i = 0; i < 50000; i++) t += f(o); return t; })()",
        "350000",
    ),
    (
        "(() => { let last; for (let i = 0; i < 30000; i++) { last = { '\\ud800': i }; last['\\udbff'] = -i; } return Object.keys(last).map(u).join() + '|' + last['\\ud800'] + '|' + last['\\udbff']; })()",
        "d800,dbff|29999|-29999",
    ),
];

/// How the code runs: interpreted, and as machine code from the first call and from the usual one.
#[derive(Clone, Copy, Debug)]
enum Tier {
    Interpreter,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Immediate,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Default,
}

const TIERS: &[Tier] = &[
    Tier::Interpreter,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Tier::Immediate,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Tier::Default,
];

fn outcome(text: &str, tier: Tier) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = match tier {
        Tier::Interpreter => Executor::default(),
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        Tier::Immediate => Executor::default().with_tier(j8jit::Jit::from(0)),
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        Tier::Default => Executor::default().with_tier(j8jit::Jit::default()),
    };
    let cx = isolate.create_context(&Builtins);
    let text = format!("{PRELUDE}; {text}");
    let r = executor.eval(&mut isolate, &cx, &Source { text: &text, file: "names.js" });
    isolate.enter(&cx, &executor, |a| {
        let v = match r {
            Ok(g) => a.local(&g),
            Err(_) => a.take_exception(),
        };
        String::from(&**a.to_string(v).expect("ToString"))
    })
}

fn check(cases: &[(&str, &str)]) {
    let bad: Vec<String> = cases
        .iter()
        .flat_map(|(text, want)| {
            TIERS.iter().filter_map(move |&tier| {
                let got = outcome(text, tier);
                (got != *want).then(|| format!("{text}\n  tier: {tier:?}\n  want: {want}\n  got:  {got}"))
            })
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn names_keep_their_lone_surrogates() {
    check(CASES);
}

#[test]
fn names_keep_their_lone_surrogates_in_hot_code() {
    check(HOT);
}
