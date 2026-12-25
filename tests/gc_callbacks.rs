//! Callbacks the engine makes can be collected in, which moves every value. Each case here has a callback make garbage
//! enough for that, and then checks what the engine goes on with: the values it kept, the ones it was given and what
//! the callbacks before returned.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

const THRESHOLD: NonZeroUsize = NonZeroUsize::new(256 << 10).unwrap();

const PRELUDE: &str = r"
const churn = (v) => { let t = []; for (let i = 0; i < 3000; i++) { t.push({ i, s: 'x' + i }); if (t.length > 300) t = []; } return v; };
const box = (i) => ({ i, s: 'v' + i, inner: [i, 'w' + i] });
const boxes = (n) => { const r = []; for (let i = 0; i < n; i++) r.push(box(i)); return r; };
const whole = (o, i) => o && o.i === i && o.s === 'v' + i && o.inner[0] === i && o.inner[1] === 'w' + i;
const all = (list, n) => list.length === n && list.every((o, i) => whole(o, i));
const fail = [];
const expect = (name, ok) => { if (!ok) fail.push(name); };
const throws = (f) => { try { f(); } catch (e) { return e; } };
";

const CASES: &[(&str, &str)] = &[
    (
        "getters and setters",
        r"
const o = { b: box(1), get a() { churn(); return this.b; }, set a(v) { churn(); this.b = v; } };
const child = Object.create(o);
const key = 'a', sym = Symbol('s');
Object.defineProperty(o, sym, { get() { churn(); return this.b; }, set(v) { churn(); this.b = v; } });
Object.defineProperty(o, 7, { get() { churn(); return this.b; }, set(v) { churn(); this.b = v; } });
for (let i = 0; i < 6; i++) {
  const v = box(i);
  expect('store gives its value ' + i, (o.a = v) === v && (o[key] = v) === v && (o[sym] = v) === v && (o[7] = v) === v);
  expect('load ' + i, o.a === v && o[key] === v && o[sym] === v && o[7] === v && whole(o.a, i));
  child.a = v;
  expect('on the receiver ' + i, child.b === v && child.a === v);
  const { a, ['a']: again, ...rest } = o;
  expect('destructured ' + i, a === v && again === v && !('a' in rest) && rest.b === v);
  o.a.count = (o.a.count ?? 0) + 1;
  o.a.count += 1;
  expect('compound ' + i, v.count === 2);
}
class C { #v = box(0); get v() { churn(); return this.#v; } set v(x) { churn(); this.#v = x; } get #p() { churn(); return this.#v; } set #p(x) { churn(); this.#v = x; } swap(x) { this.#p = x; return this.#p; } }
class D extends C { get v() { return super.v; } set v(x) { super.v = x; } }
const d = new D(), x = box(3);
expect('private', d.swap(x) === x && d.v === x);
d.v = box(4);
expect('super', whole(d.v, 4));
Object.defineProperty(String.prototype, 'boxed', { configurable: true, get() { churn(); return [String(this), box(5)]; } });
for (let i = 0; i < 4; i++) expect('of a primitive', 'text'.boxed[0] === 'text' && whole('text'.boxed[1], 5));
delete String.prototype.boxed;
expect('thrown by a getter', throws(() => ({ get a() { churn(); throw box(6); } }).a).i === 6);
expect('thrown by a setter', throws(() => { ({ set a(v) { churn(); throw v; } }).a = box(7); }).i === 7);
",
    ),
    (
        "proxies",
        r"
const seen = [];
const target = { a: box(1), [Symbol.for('s')]: box(2) };
const p = new Proxy(target, {
  get(t, k, r) { churn(); seen.push([t === target, k, r === p]); return churn(t[k]); },
  set(t, k, v, r) { churn(); seen.push([t === target, k, r === p]); t[k] = v; return churn(true); },
});
for (let i = 0; i < 6; i++) {
  const v = box(i);
  p.a = v; p['b' + i] = v; p[Symbol.for('s')] = v;
  expect('proxy ' + i, p.a === v && p['b' + i] === v && p[Symbol.for('s')] === v && whole(target['b' + i], i));
}
expect('what the traps saw', seen.length === 36 && seen.every(([t, k, r]) => t && r && (k === 'a' || typeof k === 'symbol' || /^b\d$/.test(k))));
const below = Object.create(p);
expect('inherited', whole(below.a, 5));
const fixed = Object.defineProperty({}, 'fixed', { value: box(1) });
const liar = new Proxy(fixed, { get() { return churn(box(1)); }, set() { return churn(true); } });
expect('get invariant', throws(() => liar.fixed) instanceof TypeError);
expect('set invariant', throws(() => { liar.fixed = 1; }) instanceof TypeError);
const no = new Proxy({}, { set() { return churn(false); } });
const refused = throws(() => { 'use strict'; no['na' + 'me'] = 1; });
expect('a refused store', refused instanceof TypeError && /name/.test(refused.message));
expect('a refused store of a symbol', /mine/.test(throws(() => { 'use strict'; no[Symbol('mine')] = 1; }).message));
no.quiet = 1;
const f = new Proxy(function () {}, { apply(t, self, args) { churn(); return [self, ...args]; }, construct(t, args, nt) { churn(); return { args, nt }; } });
const self = box(8), arg = box(9);
const called = f.call(self, arg, 1), made = new f(arg, 2);
expect('apply', called[0] === self && called[1] === arg && called[2] === 1);
expect('construct', made.args[0] === arg && made.args[1] === 2 && made.nt === f);
const through = new Proxy(class { constructor(v) { churn(); this.v = v; } }, {});
expect('no trap', new through(arg).v === arg);
",
    ),
    (
        "arrays",
        r"
const from = boxes(40), n = from.length;
expect('forEach', (() => { const got = []; from.forEach((v, i, a) => { churn(); got.push(a === from && from[i] === v && v); }); return all(got, n); })());
expect('map', all(from.map((v) => churn(v)), n));
expect('filter', from.filter((v) => churn(v.i % 2)).every((v, i) => whole(v, i * 2 + 1)));
expect('some', from.some((v, i) => churn(whole(v, i) && i === 39)) && !from.some(() => churn(false)));
expect('every', from.every((v, i) => churn(whole(v, i))));
expect('find', from.find((v) => churn(v.i === 30)) === from[30] && from.find(() => churn()) === undefined);
expect('findIndex', from.findIndex((v) => churn(v.i === 30)) === 30);
expect('findLast', from.findLast((v) => churn(v.i === 3)) === from[3] && from.findLastIndex((v) => churn(v.i === 3)) === 3);
expect('reduce', all(from.reduce((acc, v, i, a) => { churn(); if (a[i] === v) acc.push(v); return acc; }, []), n));
expect('reduce without a start', from.reduce((a, b) => churn(b)) === from[39] && whole(from.reduceRight((a, b) => churn(b)), 0));
expect('reduceRight', all(from.reduceRight((acc, v) => { churn(); return [v, ...acc]; }, []), n));
expect('flatMap', all(from.flatMap((v) => churn(v.i % 2 ? [] : [v, from[v.i + 1]])), n));
expect('Array.from', all(Array.from(from, (v) => churn(v)), n) && all(Array.from({ length: n, ...from }, (v) => churn(v)), n) && all(Array.from({ length: n }, (_, i) => churn(box(i))), n));
expect('Array.from with a this', Array.from(from, function (v) { churn(); return this === from && v; }, from).every((v, i) => whole(v, i)));
const like = { length: n, ...from };
expect('array-likes', all(Array.prototype.map.call(like, (v) => churn(v)), n) && Array.prototype.reduce.call(like, (a, v) => churn(v)) === from[39] && Array.prototype.find.call(like, (v) => churn(v.i === 20)) === from[20]);
const closed = [];
const it = { i: 0, [Symbol.iterator]() { return this; }, next() { return { value: this.i++, done: false }; }, return() { closed.push(this === it); return {}; } };
expect('a mapper that throws closes the iterator', whole(throws(() => Array.from(it, (v) => { churn(); if (v === 3) throw box(3); return v; })), 3) && closed.join() === 'true');
",
    ),
    (
        "sorting",
        r"
const mixed = boxes(48).map((v, i, a) => a[(i * 29) % 48]);
const keep = mixed.slice();
expect('toSorted', all(mixed.toSorted((a, b) => churn(a.i - b.i)), 48) && mixed.every((v, i) => v === keep[i]));
expect('sort', mixed.sort((a, b) => churn(a.i - b.i)) === mixed && all(mixed, 48));
expect('stable', boxes(40).sort((a, b) => churn((a.i % 3) - (b.i % 3))).every((v, i, a) => i === 0 || a[i - 1].i % 3 < v.i % 3 || a[i - 1].i < v.i));
const holes = [box(1), , undefined, box(0)];
holes.sort((a, b) => churn(a.i - b.i));
expect('holes and undefined', whole(holes[0], 0) && whole(holes[1], 1) && holes[2] === undefined && !(3 in holes));
expect('by valueOf', boxes(20).reverse().sort((a, b) => churn({ valueOf: () => churn(a.i - b.i) })).every((v, i) => whole(v, i)));
expect('a comparator that throws', whole(throws(() => boxes(9).sort((a, b) => { churn(); throw box(2); })), 2));
",
    ),
    (
        "maps and sets",
        r"
const map = new Map(boxes(30).map((v) => [box(v.i), v])), set = new Set(boxes(30));
let got = [];
map.forEach(function (v, k, m) { churn(); if (m === map && this === set && whole(k, v.i)) got.push(v); }, set);
expect('Map.forEach', all(got, 30));
got = [];
set.forEach((v, k, s) => { churn(); if (s === set && k === v) got.push(v); });
expect('Set.forEach', all(got, 30));
got = [];
const live = new Set([0, 1, 2, 3, 4, 5]);
live.forEach((v) => { churn(); got.push(v); live.delete(v); if (v === 2) { live.delete(3); live.add(9); } });
expect('changed on the way', got.join() === '0,1,2,4,5,9');
",
    ),
    (
        "text",
        r"
const text = Array.from({ length: 30 }, (_, i) => 'k' + i).join('-');
const want = Array.from({ length: 30 }, (_, i) => '<' + i + '>').join('-');
expect('replace', text.replace(/k(\d+)/g, (m, n, at, s) => { churn(); return s === text && s.startsWith(m, at) && '<' + n + '>'; }) === want);
expect('named groups', text.replace(/k(?<n>\d+)/g, (...a) => { churn(); return '<' + a.at(-1).n + '>'; }) === want);
expect('replaceAll', text.replaceAll('k', (m, at, s) => churn(s === text && m + 'k')) === text.replace(/k/g, 'kk'));
expect('once', 'abc'.replace('b', (m) => churn(m + m)) === 'abbc' && 'abc'.replace(/b/, (m) => churn(m + m)) === 'abbc');
expect('an answer that is an object', 'a-b'.replace(/\w/g, (m) => churn({ toString: () => churn('(' + m + ')') })) === '(a)-(b)');
const tree = { a: boxes(12), b: { c: box(1), d: [1, 2, 3] } };
const back = JSON.parse(JSON.stringify(tree), function (k, v) { churn(); return k === 'd' ? undefined : v; });
expect('reviver', all(back.a, 12) && whole(back.b.c, 1) && !('d' in back.b));
const swapped = JSON.parse('[[1,2],[3,4]]', (k, v) => churn(Array.isArray(v) ? { v } : v + 1));
expect('reviver that replaces', JSON.stringify(swapped) === '{\x22v\x22:[{\x22v\x22:[2,3]},{\x22v\x22:[4,5]}]}');
",
    ),
    (
        "generators and Reflect",
        r"
function* g(n) { for (let i = 0; i < n; i++) { const v = box(i); churn(); yield v; } return churn(box(n)); }
expect('spread', all([...g(20)], 20));
expect('for of', (() => { let i = 0; for (const v of g(20)) if (!whole(v, i++)) return false; return i === 20; })());
const by = g(1);
expect('next', whole(by.next().value, 0) && whole(by.next().value, 1) && by.next().done);
function* outer() { const kept = box(9); const r = yield* g(5); churn(); yield r; yield kept; }
expect('delegated', [...outer()].map((v) => v.i).join() === '0,1,2,3,4,5,9');
const self = box(1), arg = box(2);
expect('Reflect.apply', Reflect.apply(function (a) { churn(); return this === self && a === arg; }, self, [arg]));
class A { constructor(v) { churn(); this.v = v; } }
class B extends A { constructor(v) { super(v); churn(); this.w = v; } }
const made = Reflect.construct(A, [arg], B), b = new B(arg);
expect('Reflect.construct', made instanceof B && made.v === arg && b.v === arg && b.w === arg);
expect('bound', function (a, c) { churn(); return this === self && a === arg && c === 3; }.bind(self, arg)(3));
",
    ),
    (
        "promises",
        r"
globalThis.log = [];
const wait = (name, p, ok) => p.then((v) => { churn(); log.push(ok(v) ? 0 : name); }, (e) => log.push(name + ' ' + (e && e.stack)));
let inside = [];
const p = new Promise((resolve) => { churn(); inside.push(1); [1, 2].forEach((v) => { churn(); inside.push(v); }); resolve(churn(box(1))); });
wait('executor', p, (v) => whole(v, 1) && inside.join() === '1,1,2');
wait('executor that throws', new Promise(() => { churn(); throw box(2); }).catch((e) => churn(e)), (v) => whole(v, 2));
class P extends Promise { constructor(f) { super((a, b) => { churn(); f(a, b); }); this.mine = box(5); } }
const sub = new P((r) => r(box(3)));
wait('subclass', sub, (v) => whole(v, 3) && sub instanceof P && whole(sub.mine, 5));
wait('subclass then', sub.then((v) => churn(v)), (v) => whole(v, 3));
wait('finally', Promise.resolve(box(4)).finally(() => churn(box(0))), (v) => whole(v, 4));
wait('finally of a rejection', Promise.reject(box(5)).finally(() => churn()).catch((e) => e), (v) => whole(v, 5));
wait('Promise.try', Promise.try((a, b) => { churn(); return a === b && box(6); }, log, log), (v) => whole(v, 6));
async function* ag(n) { for (let i = 0; i < n; i++) { const v = box(i); churn(); yield v; } }
wait('async generator', (async () => { const got = []; for await (const v of ag(10)) got.push(churn(v)); return got; })(), (v) => all(v, 10));
wait('async generator asked ahead', (() => { const it = ag(3); return Promise.all([it.next(), it.next(), it.next(), it.next()]); })(), (v) => whole(v[2].value, 2) && v[3].done);
wait('async function', (async () => { const v = box(7); churn(); await null; churn(); return v; })(), (v) => whole(v, 7));
",
    ),
    (
        "one in another",
        r"
const state = { list: boxes(6) };
const reactive = (o) => new Proxy(o, {
  get(t, k, r) { churn(); const v = Reflect.get(t, k, r); return typeof v === 'object' && v ? reactive(v) : v; },
  set(t, k, v, r) { churn(); const ok = Reflect.set(t, k, v, r); effects.forEach((f) => f()); return ok; },
});
let runs = 0, last = '';
const effects = new Set();
const r = reactive(state);
effects.add(() => { runs++; last = r.list.map((v) => v.s).reduce((a, b) => churn(a + b), '').replace(/v(\d)/g, (m, d) => churn(d)); });
for (let i = 0; i < 3; i++) { r.list[i].s = 'v' + (9 - i); expect('effect ' + i, last === [9, 8, 7].slice(0, i + 1).concat([0, 1, 2, 3, 4, 5].slice(i + 1)).join('')); }
expect('runs', runs === 3 && state.list[5].inner[1] === 'w5');
",
    ),
];

fn check(jit: bool, case: &str) {
    let (_, body) = CASES.iter().find(|(name, _)| *name == case).expect("a case");
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    let before = isolate.gc_cycles();
    let mut run = |text: &str| {
        let r = executor.eval(&mut isolate, &cx, &Source { text, file: "gc_callbacks.js" });
        match r {
            Ok(r) => isolate.enter(&cx, &executor, |a| {
                while let Some(job) = a.next_job() {
                    a.run_job_safe(job).expect("a job runs");
                }
                let v = a.local(&r);
                String::from(&**a.to_string(v).expect("ToString"))
            }),
            Err(e) => isolate.enter(&cx, &executor, |a| {
                let v = a.take_exception();
                format!("{e:?}: {}", a.to_string(v).map_or_else(|_| String::new(), |s| String::from(&**s)))
            }),
        }
    };
    let text = run(&format!("{PRELUDE}\n{body}\nfail.length === 0 ? 'ok' : 'wrong: ' + fail.join('; ')"));
    assert_eq!(text, "ok", "jit {jit}");
    let late = run("globalThis.log ? log.filter((x) => x).join() || (log.length === 10 ? 'ok' : 'answers: ' + log.length) : 'ok'");
    assert_eq!(late, "ok", "jit {jit}");
    assert!(isolate.gc_cycles() > before, "jit {jit}: no collection ran, so the case proves nothing");
}

macro_rules! cases {
    ($($name:ident, $compiled:ident: $case:literal;)*) => {$(
        #[test]
        fn $name() {
            check(false, $case);
        }

        #[test]
        fn $compiled() {
            check(true, $case);
        }
    )*};
}

cases! {
    getters_and_setters, getters_and_setters_compiled: "getters and setters";
    proxies, proxies_compiled: "proxies";
    arrays, arrays_compiled: "arrays";
    sorting, sorting_compiled: "sorting";
    maps_and_sets, maps_and_sets_compiled: "maps and sets";
    text, text_compiled: "text";
    generators_and_reflect, generators_and_reflect_compiled: "generators and Reflect";
    promises, promises_compiled: "promises";
    one_in_another, one_in_another_compiled: "one in another";
}
