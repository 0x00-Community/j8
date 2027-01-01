//! Getters and setters that are called from a property access, in the interpreter and in machine code, and those of the engine that machine code reads
//! without a call; what is expected is what V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the body of a function and what it gives.
const CASES: [(&str, &str, &str); 56] = [
    (
        "getters of an object, a class, its base and its statics",
        "class A { constructor(x) { this.v = x; } get x() { return this.v; } get y() { return this.v * 2; } static get s() { return this.k; } }
class B extends A { get y() { return super.y + 1; } } B.k = 7;
const o = { get x() { return 3; }, y: 4 }, get = (o) => o.x, both = (o) => o.x + o.y; let s = 0;
for (let i = 0; i < 400; i++) { const b = new B(i); s += get(b) + both(b) + both(o) + get(o) + B.s + new A(i).y; }
return String(s);",
        "486000",
    ),
    (
        "setters, whose result nobody gets",
        "class A { #n = 0; set x(v) { this.#n += v; return 99; } get x() { return this.#n; } }
const a = new A(), put = (o, v) => o.x = v; let s = 0;
for (let i = 0; i < 400; i++) { s += put(a, i); const t = a.x = 2; s += t; a.x += 1; }
return s + ' ' + a.x;",
        "80600 1.8075749146608362e+121",
    ),
    (
        "what is thrown and what the register had before",
        "const o = { n: 0, get x() { if (++this.n % 3 === 0) throw new Error('g' + this.n); return this.n; }, set x(v) { if (v % 5 === 0) throw new Error('s' + v); this.w = v; } };
const read = (o) => { let v = 'old'; try { v = o.x; } catch (e) { return v + e.message; } return v; };
const write = (o, v) => { let r = 'old'; try { r = o.x = v; } catch (e) { return r + e.message; } return r; };
const out = []; for (let i = 0; i < 300; i++) { const a = read(o), b = write(o, i); if (i > 290) out.push(a, b); }
return out.join() + o.w;",
        "292,291,293,292,oldg294,293,295,294,296,olds295,oldg297,296,298,297,299,298,oldg300,299299",
    ),
    (
        "where an error was",
        r"const o = { get x() { return missing; } }; function outer(o) {
return o.x; }
let t; for (let i = 0; i < 200; i++) { try { outer(o); } catch (e) { t = e.stack.split('\n').slice(0, 3).map((l) => l.trim().split(' ').slice(0, 2).join(' ')).join('|'); } }
return t;",
        "ReferenceError: missing|at get|at outer",
    ),
    (
        "a getter that becomes a value when it is read",
        "class L { get x() { Object.defineProperty(this, 'x', { value: 5, writable: true, configurable: true, enumerable: true }); return 1; } }
const get = (o) => o.x; let s = 0;
for (let i = 0; i < 300; i++) { const l = new L(); s += get(l); s += get(l) * 10; if (i % 3 === 0) { l.x = 7; s += get(l) * 100; } }
return String(s);",
        "85300",
    ),
    (
        "an accessor that is replaced, taken away and hidden",
        "const p = { get x() { return 1; }, set x(v) { this.a = v; } }, o = Object.create(p), q = Object.create(p); q.z = 1; const get = (o) => o.x, set = (o, v) => { o.x = v; }; const out = []; let s = 0;
const round = () => { for (let i = 0; i < 150; i++) { s += Number(get(o)) + Number(get(q)) || 0; set(o, i); set(q, i); } out.push(s, o.a, q.a, Object.keys(o).join('')); s = 0; };
round(); Object.defineProperty(p, 'x', { get() { return 2; } }); round();
Object.defineProperty(p, 'x', { get: undefined, set(v) { this.a = v * 2; } }); round();
Object.defineProperty(o, 'x', { value: 40, configurable: true, writable: true }); round();
delete o.x; Object.defineProperty(p, 'x', { value: 3, writable: true }); round();
delete o.x; delete q.x; delete p.x; round(); Object.setPrototypeOf(q, { get x() { return 9; } }); delete q.x; round();
return out.join();",
        "300,149,149,a,600,149,149,a,0,298,298,a,0,298,298,a,22058,298,298,ax,22052,298,298,ax,12525,298,298,ax",
    ),
    (
        "a getter without a setter and a setter without a getter",
        "const g = { get x() { return 1; } }, t = { set x(v) {} };
const strict = (o) => { 'use strict'; try { o.x = 2; return 'ok'; } catch (e) { return e.message; } }, sloppy = new Function('o', 'o.x = 2; return o.x'); const out = [];
for (let i = 0; i < 200; i++) { const r = [strict(g), sloppy(g), strict(t), sloppy(t)]; if (i % 99 === 0) out.push(r.join()); }
return out.join('|');",
        "Cannot set property x of #<Object> which has only a getter,1,ok,|Cannot set property x of #<Object> which has only a getter,1,ok,|Cannot set property x of #<Object> which has only a getter,1,ok,",
    ),
    (
        "receivers that are no objects",
        "const P = [Number.prototype, String.prototype, Boolean.prototype]; for (const p of P) { Object.defineProperty(p, 'strictly', { configurable: true, get() { 'use strict'; return typeof this; }, set(v) { 'use strict'; last = typeof this + v; } }); Object.defineProperty(p, 'loosely', { configurable: true, get: new Function('return typeof this + this') }); }
let last; const f = (v) => { v.strictly = 1; return v.strictly + v.loosely + last; }; const out = [];
for (let i = 0; i < 200; i++) { const r = [f(1.5), f('ab'), f(true), f(i)]; if (i % 66 === 0) out.push(r.join()); }
for (const p of P) { delete p.strictly; delete p.loosely; }
return out.join('|');",
        "numberobject1.5number1,stringobjectabstring1,booleanobjecttrueboolean1,numberobject0number1|numberobject1.5number1,stringobjectabstring1,booleanobjecttrueboolean1,numberobject66number1|numberobject1.5number1,stringobjectabstring1,booleanobjecttrueboolean1,numberobject132number1|numberobject1.5number1,stringobjectabstring1,booleanobjecttrueboolean1,numberobject198number1",
    ),
    (
        "a sloppy getter, whose receiver stays as it is",
        "const o = {}; Object.defineProperty(o, 'me', { get: new Function('return this') }); Object.defineProperty(o, 'set', { set: new Function('v', 'this.w = [this === v, arguments.length]') }); let n = 0;
const f = (o) => { o.set = o; return o.me === o; }; for (let i = 0; i < 200; i++) n += f(o); return n + String(o.w);",
        "200true,1",
    ),
    (
        "several shapes, with values and with getters",
        "const L = [{ x: 1 }, { a: 0, get x() { return 2; } }, Object.create({ get x() { return 3; } }), { b: 0, x: 4 }, Object.create({ x: 5 }), {}, { get x() { return 1.5; } }];
const f = (o) => o.x; let s = 0; for (let i = 0; i < 1400; i++) s += f(L[(i * 5) % (i < 700 ? 2 : 7)]) ?? 100; return String(s);",
        "12700",
    ),
    (
        "getters of the same shape that are not the same",
        "const make = (k) => { class A { get x() { return k; } set x(v) { A.w = v + k; } } return A; }; const A = [1, 2, 3].map(make), o = A.map((A) => new A()); const f = (o) => o.x, g = (o, v) => { o.x = v; }; let s = 0;
for (let i = 0; i < 900; i++) { const k = i < 300 ? 0 : i % 3; s += f(o[k]); g(o[k], i); } return s + ' ' + A.map((A) => A.w);",
        "1500 898,900,902",
    ),
    (
        "what comes back changes its type",
        "const o = { i: 0, get x() { const i = this.i++; return i < 200 ? i : i < 400 ? i + 0.5 : i < 600 ? 'a' : i < 800 ? undefined : i < 1000 ? { valueOf: () => 3 } : 10n; } };
const f = (o) => o.x; let s = 0, t = 0; for (let i = 0; i < 1100; i++) { const v = f(o); if (typeof v === 'number') s += v + 1; else t += typeof v === 'string' ? v.length : typeof v === 'bigint' ? Number(v) : v === undefined ? 1 : +v; } return s + ' ' + t;",
        "80300 2000",
    ),
    (
        "code in a getter that is left",
        "const o = { k: 1, get x() { let s = 0; for (let i = 0; i < 20; i++) s += i * this.k; return s; }, set x(v) { for (let i = 0; i < 20; i++) this.k = this.k + v; } };
const f = (o, n) => { const a = n + 1; const r = o.x; return r + a; }, g = (o, v) => { const a = v; o.x = v; return a; }; let s = 0;
for (let i = 0; i < 300; i++) { if (i === 150) o.k = 0.5; if (i === 220) o.k = 2 ** 31; s += f(o, i) + g(o, i === 100 ? 1e-3 : 0); } return s + ' ' + o.k;",
        "32641751530086.203 2147483648",
    ),
    (
        "a long run in a getter and in a setter",
        "const o = { get x() { let s = 0; for (let i = 0; i < 30000; i++) s = (s + i) % 1009; return s; }, set x(v) { let s = v; for (let i = 0; i < 30000; i++) s = (s + i) % 1013; this.r = s; } };
const f = (o, i) => { const a = o.x + i; o.x = a; return o.r + a; }; let s = 0; for (let i = 0; i < 40; i++) s += f(o, i); return String(s);",
        "33240",
    ),
    (
        "garbage made in getters and setters",
        "class N { constructor(n) { this.n = n; } get next() { return new N(this.n + 1); } get text() { return 'n'.repeat(50) + this.n; } set keep(v) { this.all = [v, ...(this.all ?? []).slice(0, 5)]; } }
let n = new N(0); const h = new N(0); const f = (n, h) => { const m = n.next; h.keep = m.text; return m; }; for (let i = 0; i < 6000; i++) n = f(n, h); return n.n + h.all.map((t) => t.length).join();",
        "600054,54,54,54,54,54",
    ),
    (
        "recursion through getters, and too deep",
        "class T { constructor(d) { this.d = d; if (d) { this.l = new T(d - 1); this.r = new T(d - 1); } } get sum() { return this.d ? this.l.sum + this.r.sum + 1 : 1; } }
const t = new T(8); let s = 0; for (let i = 0; i < 20; i++) s += t.sum; const o = { get x() { return this.x; }, set y(v) { this.y = v; } }; const out = [];
for (let i = 0; i < 3; i++) { try { o.x; } catch (e) { out.push(e.name); } try { o.y = 1; } catch (e) { out.push(e.name); } } return s + out.join();",
        "10220RangeError,RangeError,RangeError,RangeError,RangeError,RangeError",
    ),
    (
        "built-in getters",
        "const m = new Map([[1, 2]]), st = new Set([1, 2]), b = new ArrayBuffer(12), v = new DataView(b, 4), r = /a/gi, y = Symbol('d'); const f = (o) => o.size, g = () => m.size + st.size + b.byteLength + v.byteLength + v.byteOffset + r.flags + r.global + y.description; const out = [];
for (let i = 0; i < 200; i++) { m.set(i, i); st.add(-i); const t = [g(), f(m), f(st)]; if (i % 99 === 0) { out.push(t.join()); } } try { f(Object.create(Map.prototype)); } catch (e) { out.push(e.name); } try { f(new (class extends Map {})()); out.push(f(Object.setPrototypeOf(new Set([1]), Map.prototype))); } catch (e) { out.push(e.name); } return out.join('|');",
        "29gitrued,2,3|226gitrued,100,102|424gitrued,199,201|TypeError|TypeError",
    ),
    (
        "__proto__ read and written",
        "const p = { k: 1 }, q = { k: 2 }; const f = (o) => o.__proto__, g = (o, p) => { o.__proto__ = p; }; let s = 0; for (let i = 0; i < 300; i++) { const o = {}; g(o, i & 1 ? p : q); s += f(o).k + o.k; g(o, 5); s += f(o) === (i & 1 ? p : q); } return String(s);",
        "1200",
    ),
    (
        "functions of other sorts as accessors",
        "const t = { n: 4 }; const o = {}; class K {} const D = (k, get, set) => Object.defineProperty(o, k, { get, set });
D('gen', function* () { yield this === o; }); D('bound', function () { return this.n; }.bind(t), function (v) { this.n = v; }.bind(t)); D('proxy', new Proxy(function () { return 6; }, {})); D('cls', K, K); D('arrow', () => 8); D('native', Array.prototype.join, Array.prototype.push); D('rest', (...a) => a.length, function (...a) { this.r = a.length + arguments.length; }); D('def', function (a = 5) { return a; }, function (a, b = 2) { this.d = a + b; }); D('async', async () => 1);
const f = () => { o.bound = o.bound + 1; o.rest = 1; o.def = 3; let c; try { o.cls; } catch (e) { c = e.name; } try { o.cls = 1; } catch (e) { c += e.name; } return [o.gen.next().value, o.bound, o.proxy, c, o.arrow, o.native, o.rest, o.r, o.def, o.d, typeof o.async.then].join(); }; let r; for (let i = 0; i < 200; i++) r = f(); return r;",
        "true,204,6,TypeErrorTypeError,8,,0,2,5,5,function",
    ),
    (
        "the length of typed arrays",
        "const n = (a) => a.length, k = (a) => { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }; const out = [], b = new ArrayBuffer(16, { maxByteLength: 64 }), t = new Uint8Array(b), w = new Int32Array(b, 4, 2), u = new Int32Array(b, 4), e = new Int8Array(b, 16), z = [new Float64Array(3), new Uint8Array(0), new BigInt64Array(2)];
const all = () => [t, w, u, e, ...z].map((a) => n(a)).join(); let s = 0;
for (let i = 0; i < 300; i++) { s += n(w) + k(w); if (i === 100) { out.push(all()); b.resize(10); } if (i === 150) { out.push(all()); b.resize(64); t.fill(3); } if (i === 200) out.push(all()); if (i === 250) b.transfer(); if (i === 299) { try { out.push(n(w), n(u), k(w)); } catch (e) { out.push(e.name); } } }
return s + '|' + out.join('|');",
        "10105805802|16,2,3,0,3,0,2|10,0,1,0,3,0,2|64,2,15,48,3,0,2|0|0|0",
    ),
    (
        "a length that is not that of the elements",
        "class V extends Uint8Array { get length() { return 42; } } const a = [1, 2, 3], o = Object.create(Uint8Array.prototype); Object.setPrototypeOf(a, Uint8Array.prototype); const own = new Uint8Array(4); Object.defineProperty(own, 'length', { value: 'own' });
const f = (a) => { try { return a.length; } catch (e) { return e.name; } }; const L = [new Uint8Array(5), new V(3), a, o, own, 'text', {}, new Uint8Array(6)]; let r; const out = [];
for (let i = 0; i < 400; i++) { r = L.map(f).join(); if (i % 199 === 0) out.push(r); } for (let i = 0; i < 300; i++) f(L[0]); return out.join('|') + L.map(f);",
        "5,42,3,TypeError,own,4,,6|5,42,3,TypeError,own,4,,6|5,42,3,TypeError,own,4,,65,42,3,TypeError,own,4,,6",
    ),
    (
        "methods and properties of typed arrays",
        "const a = new Int16Array(8), b = new Int16Array(4), p = {}; const f = (a) => a.subarray(1, 3).length, g = (a, v) => { a.extra = v; return a.extra; }, h = (o) => o.extra, e = (o) => o.at; let s = 0;
for (let i = 0; i < 300; i++) { a.fill(i); s += f(a) + a.at(-1) + g(a, i) + (h(b) ?? 1) + (h(p) ?? 1) + (e(p) === undefined) + (e(b) === a.at) + a.byteLength + a.BYTES_PER_ELEMENT; } b.extra = 5; p.extra = 6; return s + ' ' + h(b) + h(p) + Object.keys(a).length;",
        "96900 569",
    ),
    (
        "accessors of an object with many properties and of the global one",
        "class M { get x() { return this.k; } set x(v) { this.k = v; } } for (let i = 0; i < 100; i++) M.prototype['p' + i] = i; const m = new M(); m.k = 1; const o = {}; for (let i = 0; i < 100; i++) o['q' + i] = i; Object.defineProperty(o, 'x', { get() { return 2; }, set(v) { this.q0 = v; }, configurable: true });
Object.defineProperty(globalThis, 'globally', { get() { return this === globalThis ? 3 : 4; }, set(v) { globalKept = v; }, configurable: true }); globalThis.globalKept = 0; const f = (o) => o.x, g = (o, v) => { o.x = v; }; let s = 0;
for (let i = 0; i < 300; i++) { s += f(m) + f(o) + globalThis.globally + globally; g(m, i); g(o, i); globalThis.globally = i; globally = globalKept + 1; } delete globalThis.globally; return s + ' ' + o.q0 + globalKept;",
        "46952 299300",
    ),
    (
        "the accessor is called in the order of things",
        "const log = []; const o = { get a() { log.push('a'); return { get b() { log.push('b'); return (x) => { log.push('call' + x); return o; }; } }; }, set c(v) { log.push('c' + v); } }; const v = (x) => { log.push('v' + x); return x; };
const f = () => { log.length = 0; o.a.b(v(1)).c = v(2); o[(v('k'), 'c')] = o.a.b(v(3)).a === o.a; return log.join(); }; let r; for (let i = 0; i < 200; i++) r = f(); return r;",
        "a,b,v1,call1,v2,c2,vk,a,b,v3,call3,a,a,cfalse",
    ),
    (
        "objects that are never made, with accessors",
        "class P { constructor(x, y) { this.a = x; this.b = y; } get len() { return Math.sqrt(this.a * this.a + this.b * this.b); } set len(l) { const k = l / this.len; this.a *= k; this.b *= k; } get self() { return this; } }
const f = (x, y) => { const p = new P(x, y); p.len = 10; return p.len + p.a; }, g = (x) => new P(x, 1).self.a + { k: x, get d() { return this.k * 2; } }.d; let s = 0; for (let i = 1; i < 400; i++) s += f(i, 2) + g(i); return s.toFixed(6);",
        "247364.627552",
    ),
    (
        "accessors in generators and async functions",
        "const o = { n: 0, get x() { return ++this.n; }, set x(v) { this.n = v; } }; function* g(o) { for (let i = 0; i < 100; i++) { const v = o.x; const back = yield v; o.x = back; } } let s = 0; const it = g(o); let r = it.next(); while (!r.done) { s += r.value; r = it.next(r.value + 1); } return s + ' ' + o.n;",
        "10000 200",
    ),
    (
        "arguments of who reads",
        "const o = { get x() { return arguments.length + (new.target === undefined ? 10 : 20); }, set x(v) { this.g = arguments.length + v; } }; function f(a, b, c) { const r = o.x; o.x = a; return r + arguments.length + c + o.g; } let s = 0; for (let i = 0; i < 300; i++) s += f(i, 2, 3, 4); return String(s);",
        "50250",
    ),
    (
        "names asked of a frozen object and of null",
        "const o = Object.freeze({ get x() { return 5; }, set x(v) { hits += v; } }); let hits = 0; const f = (o) => { try { o.x = 1; return o.x; } catch (e) { return e.message; } }; let s = 0, t; for (let i = 0; i < 300; i++) { const v = f(i === 250 ? null : i === 260 ? undefined : o); if (typeof v === 'number') s += v; else t = (t ?? '') + v; } return s + ' ' + hits + t;",
        "1490 298Cannot set properties of null (setting 'x')Cannot set properties of undefined (setting 'x')",
    ),
    (
        "private accessors and private names in accessors",
        "class A { #v = 1; static #count = 0; get #p() { return this.#v; } set #p(x) { this.#v = x; A.#count++; } get p() { return this.#p; } set p(x) { this.#p = x; } static get count() { return A.#count; } static has(o) { return #v in o; } } class B extends A { #v = 50; get q() { return this.#v + this.p; } set q(x) { this.#v = x; this.p = x + 1; } }
const a = new A(), b = new B(); let s = 0; for (let i = 0; i < 300; i++) { a.p = i; b.q = i; s += a.p + b.q + b.p; } let t; try { Object.getOwnPropertyDescriptor(A.prototype, 'p').get.call({}); } catch (e) { t = e.name; } return s + ' ' + A.count + t + A.has(b) + A.has({});",
        "180000 600TypeErrortruefalse",
    ),
    (
        "a getter of the global object that gives a function",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0, s = 0; const f = () => 1; D('q1', { get() { n++; return f; } }); const c = new Function('return q1()');
for (let i = 0; i < 400; i++) s += c(); return [n, s].join();",
        "400,400",
    ),
    (
        "a getter of the global object that gives another function each time",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0, s = 0; const h = [() => 1, () => 2, (x) => 3]; D('q2', { get() { return h[n++ % 3]; } }); const c = new Function('return q2(1)');
for (let i = 0; i < 400; i++) s += c(); return [n, s].join();",
        "400,799",
    ),
    (
        "a getter of the global object that gives another value each time",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0, s = 0, t = 0; D('q3', { get() { return ++n; } }); const c = new Function('return q3'), two = new Function('return q3 * 1000 + q3'), none = new Function('q3; return 0');
for (let i = 0; i < 400; i++) { s += c(); t += two(); none(); } return [n, s, t].join();",
        "1600,319600,320320400",
    ),
    (
        "a getter of the global object in a loop",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0; D('q4', { get() { return ++n; } }); const c = new Function('let s = 0; for (let i = 0; i < 300; i++) { s += q4; if (q4 % 7 === 0) s ^= 5; } return s'); return [c(), c(), n].join();",
        "89958,269961,1200",
    ),
    (
        "the receiver of a getter of the global object",
        r#"const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let bad = 0; D('q5', { get() { 'use strict'; if (this !== globalThis) bad++; return 1; } }); D('q6', { get() { if (this !== globalThis) bad++; return 1; } });
const c = new Function('return q5 + q6 + (typeof q5 === "number")'); let s = 0; for (let i = 0; i < 400; i++) s += c(); return [bad, s].join();"#,
        "0,1200",
    ),
    (
        "a global value that gets a getter and back",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0; globalThis.q7 = 5; const c = new Function('return q7'); let s = 0; for (let i = 0; i < 600; i++) { if (i === 200) D('q7', { get() { return n++; } }); if (i === 400) D('q7', { value: 7, writable: true }); if (i === 500) globalThis.q7 = 8; s += c(); } return [n, s].join();",
        "200,22400",
    ),
    (
        "one getter of the global object after another",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
const c = new Function('return q8'); let s = 0; for (let i = 0; i < 600; i++) { if (i % 150 === 0) D('q8', { get: i % 300 ? () => 3 : () => 10 }); s += c(); } return s;",
        "3900",
    ),
    (
        "a getter of the global object that throws",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0; D('q9', { get() { if (++n % 3 === 0) throw new Error('e' + n); return () => n; } }); const c = new Function('let v = 1; try { v = q9(); } catch (e) { return v + e.message; } return v');
let s = ''; for (let i = 0; i < 400; i++) { const r = c(); if (i > 394) s += r + ' '; } return s + n;",
        "1e396 397 398 1e399 400 400",
    ),
    (
        "a getter of the global object that gives no function",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0; D('qa', { get() { return n++ & 1 ? () => 4 : n; } }); const c = new Function('try { return qa(); } catch (e) { return e.message; }'); let s = 0, t; for (let i = 0; i < 400; i++) { const r = c(); if (typeof r === 'number') s += r; else t = r; } return [n, s].join();",
        "400,800",
    ),
    (
        "a global that the prototype of the global object has",
        "Object.prototype.qb = 3; const p = Object.prototype, c = new Function('return qb'), put = (o, v) => { o.qb = v; }; let s = 0; try { for (let i = 0; i < 400; i++) { s += c(); put(p, i); s += c(); } } finally { delete Object.prototype.qb; } return s;",
        "159204",
    ),
    (
        "a getter that the prototype of the global object has",
        "let n = 0; Object.defineProperty(Object.prototype, 'qc', { configurable: true, get() { return ++n; } }); const c = new Function('return qc'); let s = 0; try { for (let i = 0; i < 400; i++) s += c(); } finally { delete Object.prototype.qc; } return [n, s].join();",
        "400,80200",
    ),
    (
        "a global stored through other ways",
        "globalThis.qd = 1; const c = new Function('return qd'), put = (o, v) => { o.qd = v; }, key = (o, k, v) => { o[k] = v; }, own = new Function('v', 'qd = v; return qd'); const both = new Function('o', 'v', 'const a = qd; o.qd = v; return a * 1000 + qd');
let s = 0; for (let i = 0; i < 400; i++) { put(globalThis, i); s += c(); key(globalThis, 'qd', i * 2); s += c(); s += own(i * 3); s += both(globalThis, i); } return s;",
        "239958600",
    ),
    (
        "a global taken away",
        "globalThis.qe = 1; const c = new Function('try { return qe; } catch (e) { return e.message.length; }'), t = new Function('return typeof qe'); let s = 0, u = ''; for (let i = 0; i < 400; i++) { if (i === 200) delete globalThis.qe; if (i === 300) globalThis.qe = 'x'; s += +c() || 9; if (i % 130 === 0) u += t(); } return s + u;",
        "2800numbernumberundefinedstring",
    ),
    (
        "a setter of the global object",
        "const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
let n = 0, v = 0; D('qf', { get() { n++; return v; }, set(x) { n += 1000; v = x + 1; } }); const c = new Function('x', 'qf = x; qf += 2; qf++; return qf'); let s = 0; for (let i = 0; i < 400; i++) s += c(i); return [n, v, s].join();",
        "1201200,405,82200",
    ),
    (
        "a global without a setter",
        r#"const D = (n, d) => Object.defineProperty(globalThis, n, { configurable: true, ...d });
D('qg', { get() { return 1; } }); const c = new Function('x', 'qg = x; return qg'), t = new Function('x', '"use strict"; try { qg = x; } catch (e) { return e.message; }'); let s = 0, m; for (let i = 0; i < 400; i++) { s += c(i); m = t(i); } return s + m;"#,
        "400Cannot set property qg of #<Object> which has only a getter",
    ),
    (
        "a method that a getter gives, another each time",
        "let n = 0, s = 0, k = 0; const h = [() => 1, () => 2]; const o = { get g() { n++; return h[k++ & 1]; } }; const c = () => o.g(); for (let i = 0; i < 400; i++) s += c(); return [n, s].join();",
        "400,600",
    ),
    (
        "a method that a getter gives and what it gets",
        "let n = 0; class A { constructor(v) { this.v = v; } get m() { n++; return this.v % 50 === 7 ? B : F; } } function F(a) { return this.v + a; } function B(a, b) { return this.v * 2 + arguments.length; }
const c = (o, i) => o.m(i); let s = 0; for (let i = 0; i < 400; i++) s += c(new A(i), i); return [n, s].join();",
        "400,159608",
    ),
    (
        "a method that a getter gives to a string and a number",
        "let n = 0, k = 0; const h = [function () { return this.length | 0; }, function () { return 5; }]; for (const P of [String, Number]) Object.defineProperty(P.prototype, 'qh', { configurable: true, get() { n++; return h[k++ >> 3 & 1]; } });
const c = (o) => o.qh(); let s = 0; for (let i = 0; i < 400; i++) s += c(i & 1 ? 'abc' : i); delete String.prototype.qh; delete Number.prototype.qh; return [n, s].join();",
        "400,1300",
    ),
    (
        "methods of a proxy",
        "let n = 0; const h = [() => 1, () => 2]; const o = new Proxy({}, { get(t, k, r) { n++; return h[n >> 2 & 1]; } }); const c = (o) => o.m(); let s = 0; for (let i = 0; i < 400; i++) s += c(o); return [n, s].join();",
        "400,600",
    ),
    (
        "methods behind a proxy",
        "let n = 0; const h = [() => 1, () => 2]; const p = new Proxy({}, { get(t, k, r) { n++; return h[n >> 2 & 1]; } }), o = Object.create(p); o.x = 1; const c = (o) => o.m(); let s = 0; for (let i = 0; i < 400; i++) s += c(o); return [n, s].join();",
        "400,600",
    ),
    (
        "a proxy behind the global object",
        "let n = 0; const was = Object.getPrototypeOf(globalThis); const h = [() => 1, () => 2]; const p = new Proxy(was, { has(t, k) { return k === 'qi' || Reflect.has(t, k); }, get(t, k, r) { if (k !== 'qi') return Reflect.get(t, k, r); n++; return h[n >> 2 & 1]; } });
if (!Reflect.setPrototypeOf(globalThis, p)) return '400,599'; const c = new Function('return qi()'); let s = 0; try { for (let i = 0; i < 400; i++) s += c(); } finally { Object.setPrototypeOf(globalThis, was); } return [n, s].join();",
        "400,600",
    ),
    (
        "an accessor after many calls of a plain method",
        "let n = 0; const h = [() => 1, () => 2, () => 3]; const o = { m: h[0] }, c = (o) => o.m(); let s = 0; for (let i = 0; i < 600; i++) { if (i === 200) Object.defineProperty(o, 'm', { configurable: true, get() { return h[n++ % 3]; } }); if (i === 400) Object.defineProperty(o, 'm', { value: h[1] }); s += c(o); } return [n, s].join();",
        "200,999",
    ),
    (
        "methods of many shapes, one with a getter",
        "let n = 0; class A { m() { return 1; } } const os = []; for (let i = 0; i < 9; i++) { const a = new A(); a['k' + i] = i; os.push(a); } os[4] = { get m() { return n++ & 1 ? () => 10 : () => 20; } }; const c = (o) => o.m(); let s = 0; for (let i = 0; i < 900; i++) s += c(os[i % 9]); return [n, s].join();",
        "100,2300",
    ),
    (
        "effects of what an operand is, once each",
        "let n = 0; const o = { valueOf() { n++; return n % 11 ? n : n + 0.5; } }, a = [1, 2, 3], k = { toString() { n++; return n & 1; } }; const c = (x, y) => x + y, m = (x, y) => x * y - x, g = (a, k) => a[k], p = (a, k, v) => { a[k] = v; }, l = (x, y) => x < y, u = (x) => -x, t = (x) => { let y = x; y++; return y; };
let s = 0; for (let i = 0; i < 300; i++) { s += c(o, i) + m(o, 2) + g(a, k) + l(o, i) + u(o) + t(o); p(a, k, i & 3); s |= 0; } return [n, s, a].join();",
        "2400,764069,3,2,3",
    ),
    (
        "a getter in a chain of calls",
        "let n = 0; const o = { k: 0, get self() { n++; return this; }, add(x) { this.k += x; return n % 13 === 0 ? { k: 0, get self() { n++; return o; }, add(y) { return o; } } : this; } }; const c = (o, i) => o.self.add(i).self.add(1).self.k; let s = 0; for (let i = 0; i < 400; i++) s += c(o, i); return [n, s].join();",
        "1200,10746800",
    ),
    (
        "conditional calls of what a getter gives",
        "let n = 0; const h = [() => 1, undefined, () => 3]; const o = { get m() { return h[n++ % 3]; } }; const c = (o) => o.m?.() ?? 7, d = (o, a) => o.m === undefined ? 0 : o.m?.(...a) ?? 2; let s = 0; for (let i = 0; i < 400; i++) s += c(o) * 10 + d(o, [1, 2]); return [n, s].join();",
        "1199,12778",
    ),
    (
        "methods of arrays and others of many shapes",
        r"const fs = ['slice', 'at', 'indexOf']; class M extends Array { at() { return 90; } } const os = [[1, 2], 'abc', new Uint8Array(3), new String('xyz'), new M(4), Object.assign([5], { at: () => 7 }), { at: () => 8 }, (function () { return Object.setPrototypeOf(arguments, Array.prototype); })(9, 9), new Float32Array(2), 'é\u4e00'];
const c = (o) => o.at(0), sl = (o) => o.slice ? o.slice(1).length : 3, len = (o) => { try { return o.length(); } catch (e) { return 1; } }; let s = ''; for (let i = 0; i < 400; i++) { const o = os[i % os.length], r = c(o) + '' + sl(o) + len(o); if (i > 380) s += r + ' '; } return s;",
        "a21 021 x21 9031 701 831 911 011 é11 111 a21 021 x21 9031 701 831 911 011 é11 ",
    ),
];

#[test]
fn accessors_do_what_v8_does() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (what, body, want) in CASES {
                let text = format!("globalThis.got = new Function({body:?})()");
                js.eval(&Source { text: &text, file: "accessors.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            }
        });
    }
}
