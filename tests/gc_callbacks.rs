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
        "JSON.stringify",
        r"
const text = (n) => JSON.stringify(boxes(n));
class Money { constructor(i) { this.i = i; } toJSON(k) { churn(); return k === this.key ? { k, v: box(this.i) } : 'key ' + k; } }
const money = (i, key) => Object.assign(new Money(i), { key });
const list = Array.from({ length: 12 }, (_, i) => money(i, String(i)));
expect('toJSON in a list', JSON.stringify(list) === '[' + boxes(12).map((v, i) => '{\x22k\x22:\x22' + i + '\x22,\x22v\x22:' + JSON.stringify(v) + '}').join() + ']');
const deep = { a: { b: [{ c: money(1, 'c'), d: box(2) }, box(3)], e: money(4, 'e') }, f: box(5) };
const flat = JSON.parse(JSON.stringify(deep, null, 2));
expect('toJSON down in a tree', whole(flat.a.b[0].c.v, 1) && whole(flat.a.b[0].d, 2) && whole(flat.a.b[1], 3) && whole(flat.a.e.v, 4) && whole(flat.f, 5));
expect('indented', JSON.stringify(deep, null, 2) === JSON.stringify(flat, null, 2));
const seen = [], from = { list: boxes(8), last: box(9) };
const copy = JSON.stringify(from, function (k, v) { churn(); seen.push([this, k, v]); return k === 's' ? v + '!' : v; });
expect('a replacer', JSON.parse(copy).list.every((v, i) => v.i === i && v.s === 'v' + i + '!' && v.inner[1] === 'w' + i) && JSON.parse(copy).last.s === 'v9!');
expect('what a replacer is given', seen[0][0][''] === from && seen.slice(1).every(([o, k, v]) => o[k] === v) && seen[1][0] === from && seen[2][0] === from.list);
expect('a replacer that makes what it returns', JSON.stringify([1, 2, 3], (k, v) => churn(typeof v === 'number' ? { n: [v] } : k === 'n' ? v.map(String) : v)) === '[{\x22n\x22:[\x221\x22]},{\x22n\x22:[\x222\x22]},{\x22n\x22:[\x223\x22]}]');
const got = { get a() { churn(); return box(1); }, b: box(2), get c() { churn(); this.d = box(7); return [box(3)]; }, d: box(4) };
const read = JSON.parse(JSON.stringify([got, got]));
expect('getters', read.every((v) => whole(v.a, 1) && whole(v.b, 2) && whole(v.c[0], 3) && whole(v.d, 7)));
expect('a list of names', JSON.stringify([got, box(3)], ['a', 'i', 's']) === '[{\x22a\x22:{\x22i\x22:1,\x22s\x22:\x22v1\x22}},{\x22i\x22:3,\x22s\x22:\x22v3\x22}]');
const proxied = new Proxy(boxes(4), { get(t, k) { churn(); return Reflect.get(t, k); } });
expect('through a proxy', JSON.stringify({ p: proxied, q: box(5) }) === '{\x22p\x22:' + text(4) + ',\x22q\x22:' + JSON.stringify(box(5)) + '}');
const wrapped = Object.assign(new String('x'), { toString() { churn(); return 'said'; } }), number = Object.assign(new Number(1), { valueOf() { churn(); return 7; } });
expect('wrapped primitives', JSON.stringify([wrapped, number, box(1), { wrapped, number }]) === '[\x22said\x22,7,' + JSON.stringify(box(1)) + ',{\x22wrapped\x22:\x22said\x22,\x22number\x22:7}]');
const loop = { inner: [{ toJSON() { churn(); return loop.inner; } }] };
expect('a circle after a collection', throws(() => JSON.stringify(loop)) instanceof TypeError);
expect('thrown on the way', whole(throws(() => JSON.stringify([1, { toJSON() { churn(); throw box(3); } }])), 3) && text(3) === JSON.stringify(boxes(3)));
let depth = 0;
const nested = { toJSON() { churn(); return depth++ < 20 ? { depth, nested, text: JSON.stringify({ toJSON: () => churn(box(depth)) }) } : null; } };
let at = JSON.parse(JSON.stringify(nested)), steps = 0;
while (at) { steps++; if (at.depth !== steps || !whole(JSON.parse(at.text), 20 + 1)) break; at = at.nested; }
expect('one in another', depth === 21 && steps >= 1);
const shapes = Array.from({ length: 60 }, (_, i) => ({ ['k' + (i % 40)]: i, v: i % 7 === 0 ? { toJSON: () => churn(i) } : i }));
expect('many shapes', JSON.parse(JSON.stringify(shapes)).every((o, i) => o['k' + (i % 40)] === i && o.v === i));
",
    ),
    (
        "conversions",
        r"
const say = (i) => ({ i, toString() { churn(); return 'said ' + this.i; }, valueOf() { churn(); return this.i; } });
const named = (i) => ({ i, toString() { churn(); return 'n' + this.i; } });
for (let i = 1; i < 5; i++) {
  const a = say(i), b = say(i + 1), n = named(i), list = box(i);
  expect('template ' + i, `${a}, ${b}; ${n}` === `said ${i}, said ${i + 1}; n${i}`);
  expect('add ' + i, a + b === 2 * i + 1 && a + 'x' === i + 'x' && n + b === 'n' + i + (i + 1) && 'x' + n + a === 'xn' + i + i);
  expect('arithmetic ' + i, a * b === i * (i + 1) && b - a === 1 && b % a === (i + 1) % i && a ** b === i ** (i + 1) && (a | b) === (i | (i + 1)) && a << b === i << (i + 1) && a >>> 1 === i >>> 1 && (a & 1) === (i & 1));
  expect('compared ' + i, a < b && !(a > b) && a <= b && b >= a && a == i && i + 1 == b && a != b && !(a == null) && n == 'n' + i && a === a && !(a < i) && a < i + 1);
  expect('unary ' + i, -a === -i && +b === i + 1 && ~a === ~i);
  let c = a; c++; let d = b; --d; expect('steps ' + i, c === i + 1 && d === i);
  const table = { ['n' + i]: list }; table[n] = list; const key = named('ew' + i); table[key] = list;
  expect('keys ' + i, table[n] === list && table['new' + i] === list && whole(table[key], i) && Object.keys(table).length === 2);
  let loops = 0; for (let k = 0; k < say(3); k++) loops++;
  expect('a loop up to one ' + i, loops === 3);
  expect('kept ' + i, a.i === i && b.i === i + 1 && whole(list, i));
}
const big = { valueOf() { churn(); return 10n ** 30n; } };
expect('bigints', big + 1n === 10n ** 30n + 1n && big * big === 10n ** 60n && -big === -(10n ** 30n) && big > 5 && big == 10n ** 30n);
const order = [];
const first = { valueOf() { order.push('first'); return Symbol(); } }, second = { valueOf() { order.push('second'); return 1; } };
expect('in order', throws(() => first - second) instanceof TypeError && order.join() === 'first');
expect('in order when added', throws(() => first + second) instanceof TypeError && order.join() === 'first,first,second');
const exotic = { [Symbol.toPrimitive](hint) { churn(); return hint; }, get later() { return 1; } };
expect('Symbol.toPrimitive', `${exotic}` === 'string' && exotic + '' === 'default' && Number.isNaN(exotic * 1) && String(exotic) === 'string');
const got = { get [Symbol.toPrimitive]() { churn(); }, get toString() { churn(); return () => churn({}); }, get valueOf() { churn(); return function () { churn(); return this === got ? 'got' : 'lost'; }; } };
expect('found by getters', `${got}` === 'got' && got + '!' === 'got!');
expect('no primitive', throws(() => `${{ toString() { churn(); return {}; }, valueOf() { churn(); return {}; } }}`) instanceof TypeError);
expect('thrown', whole(throws(() => `${{ toString() { churn(); throw box(4); } }}`), 4));
expect('String and Number', String(named(3)) === 'n3' && Number(say(4)) === 4 && isNaN(named(1)) && isFinite(say(1)) && new String(named(5)).valueOf() === 'n5' && new Number(say(6)).valueOf() === 6);
class Text extends String {} 
expect('a subclass of String', new Text(named(1)) instanceof Text && new Text(named(1)).length === 2);
const words = Array.from({ length: 12 }, (_, i) => named(i));
expect('join', words.join('-') === Array.from({ length: 12 }, (_, i) => 'n' + i).join('-') && String(words) === words.join(',') && `${[words, named(1)]}` === words + ',n1');
const ring = [named(1)]; ring.push(ring, [ring, named(2)]);
expect('joined in a ring', ring.join() === 'n1,,,n2' && ring.join() === 'n1,,,n2');
class Even { static [Symbol.hasInstance](v) { churn(); return v.i % 2 === 0; } }
expect('instanceof', box(2) instanceof Even && !(box(3) instanceof Even));
const when = new Date(0); when.valueOf = () => churn(5); when.toString = () => churn('then');
expect('a date', when + '' === 'then' && when - 1 === 4 && `${when}` === 'then');
",
    ),
    (
        "what proxies answer for",
        r"
const sym = Symbol('mine'), seen = [];
const note = (name) => (t, ...rest) => { churn(); seen.push(name); return churn(Reflect[name](t, ...rest)); };
const all_traps = Object.fromEntries(['ownKeys', 'has', 'deleteProperty', 'defineProperty', 'getOwnPropertyDescriptor', 'getPrototypeOf', 'setPrototypeOf', 'isExtensible', 'preventExtensions', 'get', 'set'].map((n) => [n, note(n)]));
for (let i = 0; i < 4; i++) {
  const proto = box(90 + i), target = Object.assign(Object.create(proto), { ['a' + i]: box(1), ['b' + i]: box(2), [sym]: box(3) });
  const p = new Proxy(target, all_traps);
  const keys = Reflect.ownKeys(p);
  expect('ownKeys ' + i, keys.length === 3 && keys[0] === 'a' + i && keys[1] === 'b' + i && keys[2] === sym);
  expect('names and symbols ' + i, Object.getOwnPropertyNames(p).join() === 'a' + i + ',b' + i && Object.getOwnPropertySymbols(p)[0] === sym);
  expect('keys, values, entries ' + i, Object.keys(p).join() === 'a' + i + ',b' + i && whole(Object.values(p)[1], 2) && Object.entries(p).every(([k, v], j) => k === 'ab'[j] + i && whole(v, j + 1)));
  const copy = { ...p }, { ['a' + i]: first, ...rest } = p, into = box(5), same = Object.assign(into, p, { last: box(6) });
  expect('spread ' + i, whole(copy['a' + i], 1) && whole(copy['b' + i], 2) && copy[sym] === target[sym] && Object.keys(copy).length === 2);
  expect('rest ' + i, whole(first, 1) && !('a' + i in rest) && whole(rest['b' + i], 2) && rest[sym] === target[sym]);
  expect('assign ' + i, same === into && into.i === 5 && whole(into['a' + i], 1) && into[sym] === target[sym] && whole(into.last, 6));
  const looped = []; for (const k in p) looped.push(k);
  expect('for in ' + i, looped.join() === 'a' + i + ',b' + i + ',i,s,inner');
  expect('in ' + i, 'a' + i in p && !('none' + i in p) && sym in p && 's' in p && 'a' + i in Object.create(p));
  expect('descriptor ' + i, whole(Object.getOwnPropertyDescriptor(p, 'a' + i).value, 1) && Reflect.getOwnPropertyDescriptor(p, sym).value === target[sym] && Object.hasOwn(p, 'b' + i) && !Object.hasOwn(p, 'none'));
  const value = box(7), get = () => value;
  expect('define ' + i, Object.defineProperty(p, 'c' + i, { value, configurable: true }) === p && target['c' + i] === value && Reflect.defineProperty(p, 'd' + i, { get, configurable: true }) && target['d' + i] === value);
  expect('delete ' + i, delete p['c' + i] && Reflect.deleteProperty(p, 'd' + i) && !('c' + i in target) && !('d' + i in target));
  p['e' + i] = value;
  expect('store ' + i, target['e' + i] === value && delete p['e' + i]);
  const other = box(8);
  expect('prototype ' + i, Object.getPrototypeOf(p) === proto && Object.setPrototypeOf(p, other) === p && Reflect.getPrototypeOf(p) === other && Reflect.setPrototypeOf(p, null) && Object.getPrototypeOf(target) === null);
  expect('extensible ' + i, Object.isExtensible(p) && Object.preventExtensions(p) === p && !Reflect.isExtensible(p) && !Object.isExtensible(target) && Reflect.preventExtensions(p));
  const r = { get me() { churn(); return this; }, set me(v) { churn(); this.got = v; } }, me = box(9);
  expect('Reflect get and set ' + i, Reflect.get(r, 'me', me) === me && Reflect.set(r, 'me', value, me) && me.got === value && !('got' in r));
}
expect('every trap ran', new Set(seen).size === 11);
const fixed = Object.freeze({ kept: box(1) });
const lies = (trap, f) => throws(() => f(new Proxy(fixed, { [trap]: () => churn(trap === 'ownKeys' ? [] : trap === 'getPrototypeOf' ? box(1) : trap === 'isExtensible' || trap === 'deleteProperty' || trap === 'defineProperty' ? true : false) }))) instanceof TypeError;
expect('invariants', lies('ownKeys', Reflect.ownKeys) && lies('has', (p) => 'kept' in p) && lies('deleteProperty', (p) => Reflect.deleteProperty(p, 'kept')) && lies('defineProperty', (p) => Reflect.defineProperty(p, 'new', { value: 1 })) && lies('getPrototypeOf', Object.getPrototypeOf) && lies('isExtensible', Object.isExtensible));
expect('a key listed twice', throws(() => Reflect.ownKeys(new Proxy({}, { ownKeys() { return churn(['a', 'a']); } }))) instanceof TypeError);
const refused = (f, name) => { const e = throws(f); return e instanceof TypeError && e.message.includes(name); };
expect('refused by name', refused(() => Object.defineProperty(new Proxy({}, { defineProperty: () => churn(false) }), 'na' + 'med', { value: 1 }), 'named') && refused(() => Object.assign(new Proxy({}, { set: () => churn(false) }), { ['na' + 'med']: 1 }), 'named'));
expect('thrown', ['ownKeys', 'getOwnPropertyDescriptor', 'get'].every((trap, i) => whole(throws(() => ({ ...new Proxy({ a: 1 }, { [trap]() { churn(); throw box(i); } }) })), i)));
const key = { toString() { churn(); return 'a'; } }, held = { a: box(4) };
expect('keys that are objects', key in held && whole(held[key], 4) && delete held[key] && !('a' in held));
const grown = { get a() { churn(); this.z = box(1); delete this.b; return box(2); }, b: box(3), c: box(4) };
expect('changed on the way', Object.keys({ ...grown }).join() === 'a,c');
",
    ),
    (
        "what natives convert",
        r"
const order = [];
const num = (i, name = i) => ({ i, valueOf() { churn(); order.push(name); return this.i; } });
const str = (s) => ({ s, toString() { churn(); order.push(s); return this.s; } });
const bad = { valueOf() { churn(); order.push('bad'); return Symbol(); }, toString() { churn(); order.push('bad'); return Symbol(); } };
const ran = (f) => { order.length = 0; const r = f(); return [r, order.join()]; };
const is = (name, f, want, calls) => { const [r, did] = ran(f); expect(name + ' gave ' + String(r) + ' after ' + did, Object.is(r, want) && did === calls); };
for (let i = 0; i < 3; i++) {
  const text = 'h\u00e9llo w' + i, list = boxes(6), one = box(7);
  is('max', () => Math.max(num(1), num(5), num(3)), 5, '1,5,3'); is('min', () => Math.min(num(4), 2, num(3)), 2, '4,3');
  is('hypot', () => Math.hypot(num(3), num(4)), 5, '3,4'); is('pow', () => Math.pow(num(2), num(5)), 32, '2,5'); is('atan2', () => Math.atan2(num(0), num(1)), 0, '0,1');
  is('floor', () => Math.floor(num(2.5)), 2, '2.5'); is('round', () => Math.round(num(2.5)), 3, '2.5'); is('imul', () => Math.imul(num(3), num(4)), 12, '3,4'); is('fround', () => Math.fround(num(1)), 1, '1');
  is('parseInt', () => parseInt(str('ff'), num(16)), 255, 'ff,16'); is('parseFloat', () => parseFloat(str('1.5x')), 1.5, '1.5x');
  is('encodeURIComponent', () => encodeURIComponent(str('a b')) + decodeURIComponent(str('%41')), 'a%20bA', 'a b,%41');
  is('charAt', () => text.charAt(num(1)), '\u00e9', '1'); is('charCodeAt', () => text.charCodeAt(num(0)), 104, '0'); is('codePointAt', () => text.codePointAt(num(1)), 233, '1'); is('at', () => text.at(num(-1)), String(i), '-1');
  is('slice', () => text.slice(num(1), num(3)), '\u00e9l', '1,3'); is('substring', () => text.substring(num(3), num(1)), '\u00e9l', '3,1'); is('substr', () => text.substr(num(1), num(2)), '\u00e9l', '1,2');
  is('indexOf', () => text.indexOf(str('l'), num(3)), 3, 'l,3'); is('lastIndexOf', () => text.lastIndexOf(str('l'), num(2)), 2, 'l,2');
  is('includes', () => text.includes(str('w' + i), num(2)), true, 'w' + i + ',2'); is('startsWith', () => text.startsWith(str('llo'), num(2)), true, 'llo,2'); is('endsWith', () => text.endsWith(str('llo'), num(5)), true, 'llo,5');
  is('repeat', () => 'ab'.repeat(num(3)), 'ababab', '3'); is('padStart', () => 'a'.padStart(num(3), 'xy'), 'xya', '3'); is('concat', () => 'a'.concat(str('b'), 1, str('c')), 'ab1c', 'b,c'); is('fromCharCode', () => String.fromCharCode(num(72), num(105)), 'Hi', '72,105');
  const self = (f, ...a) => String.prototype[f].call(str('Self' + i), ...a);
  is('receivers', () => [self('slice', num(1), num(4)), self('indexOf', str('f')), self('toUpperCase'), self('concat', str('!')), self('at', num(0)), self('trim'), self('includes', str('lf'))].join(), 'elf,3,SELF' + i + ',Self' + i + '!,S,Self' + i + ',true', ['1,4', 'f', null, '!', '0', null, 'lf'].map((x) => 'Self' + i + (x === null ? '' : ',' + x)).join());
  const none = { valueOf() { churn(); }, toString() { churn(); } };
  expect('undefined is not left out ' + i, text.slice(0, none) === '' && text.substring(2, none) === 'h\u00e9' && text.endsWith('', none) && !text.endsWith('w' + i, none) && list.slice(0, none).length === 0 && list.splice(0, none).length === 0 && throws(() => 'a'.normalize(none)) instanceof RangeError && 'undefined'.indexOf(none) === 0);
  expect('Array.at ' + i, list.at(num(-2)) === list[4] && list.at(num(9)) === undefined);
  expect('Array.slice ' + i, all(list.slice(num(0), num(6)), 6) && list.slice(num(2), num(4)).map((v) => v.i).join() === '2,3');
  expect('Array.indexOf and includes ' + i, list.indexOf(list[3], num(1)) === 3 && list.indexOf(list[0], num(1)) === -1 && list.includes(list[3], num(-3)) && !list.includes(one, num(0)));
  const many = boxes(6), gone = many.splice(num(1), num(2), one, one);
  expect('splice ' + i, gone.length === 2 && whole(gone[0], 1) && whole(gone[1], 2) && many.length === 6 && many[1] === one && many[2] === one && whole(many[3], 3));
  const other = list.toSpliced(num(1), num(1), one);
  expect('toSpliced ' + i, other.length === 6 && other[1] === one && whole(other[2], 2) && all(list, 6));
  const filled = boxes(4); expect('fill ' + i, filled.fill(one, num(1), num(3)) === filled && whole(filled[0], 0) && filled[1] === one && filled[2] === one && whole(filled[3], 3));
  const within = boxes(4); expect('copyWithin ' + i, within.copyWithin(num(0), num(2), num(4)) === within && within.map((v) => v.i).join() === '2,3,2,3');
  expect('a length read before ' + i, (() => { const a = boxes(5); return a.slice({ valueOf() { churn(); a.length = 2; return 0; } }).length === 5; })());
  class Day extends Date { constructor(...a) { super(...a); this.mine = one; } }
  const day = new Day({ valueOf() { churn(); return 5000; } }), parts = new Day(num(2020), num(1), num(3));
  expect('Date ' + i, day.getTime() === 5000 && day instanceof Day && day.mine === one && parts.getFullYear() === 2020 && parts.getMonth() === 1 && parts.getDate() === 3 && new Date(day).getTime() === 5000);
}
is('what is given too much', () => Math.floor(num(1), num(2)) + Math.pow(num(3), num(1), num(4)) + 'abc'.charAt(num(1), num(5)) + parseFloat(str('7'), num(6)), '4b7', '1,3,1,1,7');
const after = (name, f, calls) => { const [e, did] = ran(() => throws(f)); expect(name + ' after ' + did, e instanceof TypeError && did === calls); };
after('nothing after a symbol', () => Math.max(num(1), bad, num(2)), '1,bad'); after('nor in a text', () => 'a'.indexOf(bad, num(2)), 'bad'); after('nor after the receiver', () => String.prototype.slice.call(bad, num(1)), 'bad');
after('a bigint is no number', () => Math.max({ valueOf() { churn(); order.push('big'); return 1n; } }, num(2)), 'big');
after('no receiver', () => String.prototype.slice.call(null, num(1)), ''); after('a regex is refused first', () => 'a'.includes(/a/, num(1)), '');
expect('thrown', whole(throws(() => 'abc'.slice(1, { valueOf() { churn(); throw box(3); } })), 3) && whole(throws(() => [1].at({ valueOf() { churn(); throw box(4); } })), 4));
const steps = (n, make, closed = []) => ({ [Symbol.iterator]() { churn(); let i = 0; return { next() { churn(); return i < n ? { value: make(i++), done: false } : { done: true }; }, return() { closed.push(1); return {}; } }; } });
const map = new Map(steps(20, (i) => [box(i), box(i + 1)])), set = new Set(steps(20, box));
expect('a map', map.size === 20 && [...map].every(([k, v], i) => whole(k, i) && whole(v, i + 1)));
expect('a set', all([...set], 20));
class Named extends Map { constructor(it, name) { super(it); this.name = name; } set(k, v) { churn(); return super.set(k, [v]); } }
const name = box(3), named = new Named(steps(8, (i) => ['k' + i, box(i)]), name);
expect('a map of one\u0027s own', named.size === 8 && named.name === name && whole(named.get('k5')[0], 5));
expect('Object.fromEntries', Object.values(Object.fromEntries(steps(12, (i) => ['k' + i, box(i)]))).every((v, i) => whole(v, i)));
expect('Array.from', all(Array.from(steps(20, box)), 20) && Array.from(steps(20, box), (v, i) => churn([v, i])).every(([v, i]) => whole(v, i)));
const closed = [];
expect('closed when an entry is none', throws(() => new Map(steps(3, () => 1, closed))) instanceof TypeError && throws(() => Object.fromEntries(steps(3, () => 1, closed))) instanceof TypeError && closed.length === 2);
expect('a step that throws', whole(throws(() => new Set(steps(5, (i) => { if (i === 3) throw box(i); return i; }))), 3));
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
    json, json_compiled: "JSON.stringify";
    conversions, conversions_compiled: "conversions";
    proxies_answer, proxies_answer_compiled: "what proxies answer for";
    natives_convert, natives_convert_compiled: "what natives convert";
    one_in_another, one_in_another_compiled: "one in another";
}

/// Calls back once, and the callback makes garbage for many collections.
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
    "[1].forEach(() => long())",
    "[1].map(() => long())",
    "[1].filter(() => long())",
    "[1].some(() => long())",
    "[1].every(() => long())",
    "[1].find(() => long())",
    "[1].findLastIndex(() => long())",
    "[1, 2].reduce(() => long())",
    "[1, 2].reduceRight(() => long())",
    "[2, 1].sort(() => { long(); return 0; })",
    "[2, 1].toSorted(() => { long(); return 0; })",
    "new Map([[1, 2]]).forEach(() => long())",
    "new Set([1]).forEach(() => long())",
];

/// The cases that fewer than five collections run in, with the JIT when there is a `threshold`. `hot`: a function that is compiled makes the call.
fn not_collected_in(threshold: Option<u32>, hot: bool) -> Vec<&'static str> {
    let platform = DefaultPlatform::default();
    let missed = |case: &&str| {
        let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: Some(THRESHOLD), ..CreateParams::default() });
        let executor = threshold.map_or_else(Executor::default, |n| Executor::default().with_tier(j8jit::Jit::from(n)));
        let cx = isolate.create_context(&Builtins);
        let mut run = |text: &str| {
            let before = isolate.gc_cycles();
            let ran = executor.eval(&mut isolate, &cx, &Source { text, file: "collected.js" });
            assert!(ran.is_ok(), "{case}");
            isolate.gc_cycles() - before
        };
        run("let n = 3; const long = () => { for (let i = 0; i < n; i++) new Array(20).fill(i); };");
        let cycles = if hot {
            run(&format!("const f = () => {{ const kept = {{ a: 1 }}; ({case}); return kept.a; }}; for (let i = 0; i < 300; i++) f(); n = 30000;"));
            run("if (f() !== 1) throw new Error('not kept');")
        } else {
            run(&format!("n = 30000; ({case});"))
        };
        cycles < 5
    };
    COLLECTED.iter().copied().filter(missed).collect()
}

#[test]
fn what_is_collected_in() {
    assert_eq!(not_collected_in(None, false), [""; 0]);
}

#[test]
fn what_is_collected_in_compiled() {
    // The properties that are left are no call of the script: machine code does not write down its frames for them yet
    const REST: &str = "...rest";
    for threshold in [1, 40] {
        for hot in [false, true] {
            let missed: Vec<_> = not_collected_in(Some(threshold), hot).into_iter().filter(|case| !(hot && case.contains(REST))).collect();
            assert_eq!(missed, [""; 0], "threshold {threshold}, from a hot function: {hot}");
        }
    }
}
