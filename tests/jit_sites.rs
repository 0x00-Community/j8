//! Places in the code that meet one sort of value and later others, or come to run only when the code around them is compiled; what is expected is what
//! V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the body of a function and what it gives.
const CASES: [(&str, &str, &str); 20] = [
    (
        "equality of every two sorts of values, by code made for each of them",
        r"const big = 'ab'.repeat(20), o = { valueOf() { calls++; return 1; } }, d = new Date(0), y = Symbol('y'); let calls = 0;
const vals = [undefined, null, true, false, 0, -0, NaN, 1, 1.5, 2 ** 31, '', '0', '1', 'a', big, 'ab'.repeat(20), 'x' + big, 0n, 1n, 2n ** 70n, 2n ** 70n, y, Symbol.iterator, o, {}, [], [1], d, () => 0];
const ops = ['===', '!==', '==', '!='], sums = ops.map(() => 0); let text = '';
ops.forEach((op, k) => { for (let i = 0; i < vals.length; i++) { const f = new Function('a', 'b', `return a ${op} b ? 1 : 0`); let first = 0;
for (let n = 0; n < 12; n++) first += f(vals[i], vals[i]); let bits = ''; for (const b of vals) bits += '' + f(vals[i], b) + f(b, vals[i]); sums[k] += first; text += parseInt(bits.slice(0, 29), 2).toString(36) + parseInt(bits.slice(29), 2).toString(36) + (i % 9 ? ' ' : '\n'); } });
return [sums, calls, text].join('\n');",
        "336,12,336,12\n168\n6nq96o0\n1nxkao0 eze2o0 3quio0 1651c0 1651c0 00 iyo0 4qo0 16o0\nao0 2o0 o0 60 17romps 17romps 0tys5c 07hp1c 01vf9c\n0l2io 0l2io 011xc 09hc 02dc 0lc 05c 01c 0c\n03 27wr278vn08v\n77pfy78vn08v 8gnm678vn08v 8rw5q78vn08v 8ugv7j8vn08v 8ugv7j8vn08v 8vn08v8vn08v 8vmha78vn08v 8vmvi78vn08v 8vmz278vn08v\n8vmzy78vn08v 8vn0678vn08v 8vn0878vn08v 8vn08p8vn08v 8vn08u13ydj3 8vn08u13ydj3 8vn08v81o83j 8vn08v8o5b7j 8vn08v8trkzj\n8vn08v8v1xq7 8vn08v8v1xq7 8vn08v8vlybj 8vn08v8vmqrj 8vn08v8vmxvj 8vn08v8vmznj 8vn08v8vn03j 8vn08v8vn07j 8vn08v8vn08j\n8vn08v8vn08s 8bnthc0\n8bnthc0 ezx201vho0 4wzxc7hp6o 4wzxc7hp6o 4wzxc7hp6o 00 ezx201vho0 4qo0 16o0\n4wzuo7hp6o 4wzmo7hp1c ezx201vho0 60 17romps 17romps 0tys5c 4wzxc7hp6o ezx201vho0\n0l2io 0l2io 011xc 09hc ezx201vhmo 0lc 4wzuo7hp6o ezx201vfao 0c\n03 jz6rj8vn08v\njz6rj8vn08v 8gn36v8trikv 8qq0bj8o5b27 8qq0bj8o5b27 8qq0bj8o5b27 8vn08v8vn08v 8gn36v8trikv 8vmvi78vn08v 8vmz278vn08v\n8qq0e78o5b27 8qq0m78o5b7j 8gn36v8trikv 8vn08p8vn08v 8vn08u13ydj3 8vn08u13ydj3 8vn08v81o83j 8qq0bj8o5b27 8gn36v8trikv\n8vn08v8v1xq7 8vn08v8v1xq7 8vn08v8vlybj 8vn08v8vmqrj 8gn36v8trim7 8vn08v8vmznj 8qq0e78o5b27 8gn36v8trky7 8vn08v8vn08j\n8vn08v8vn08s ",
    ),
    (
        "equality in branches and with constants",
        r#"const big = 'ab'.repeat(20), o = { valueOf() { calls++; return 1; } }, d = new Date(0), y = Symbol('y'); let calls = 0;
const vals = [undefined, null, true, false, 0, -0, NaN, 1, 1.5, 2 ** 31, '', '0', '1', 'a', big, 'ab'.repeat(20), 'x' + big, 0n, 1n, 2n ** 70n, 2n ** 70n, y, Symbol.iterator, o, {}, [], [1], d, () => 0];
const tests = ['v === null', 'v == null', 'undefined == v', 'v !== undefined', 'v == 0', 'v === 0', 'v == 1', "v === ''", "v == '1'", "v == 'a'", 'v === true', 'v == false', 'v != 1n', 'v === 1.5', 'v === v', 'v == v', 'null != v'];
return tests.map((t) => { const f = new Function('v', `if (${t}) return 1; return 0;`); let bits = ''; for (let n = 0; n < 4; n++) { bits = ''; for (const v of vals) bits += f(v); } return t + ' ' + bits; }).join('\n') + calls;"#,
        "v === null 01000000000000000000000000000\nv == null 11000000000000000000000000000\nundefined == v 11000000000000000000000000000\nv !== undefined 01111111111111111111111111111\nv == 0 00011100001100000100000001000\nv === 0 00001100000000000000000000000\nv == 1 00100001000010000010000100100\nv === '' 00000000001000000000000000000\nv == '1' 00100001000010000010000100100\nv == 'a' 00000000000001000000000000000\nv === true 00100000000000000000000000000\nv == false 00011100001100000100000001000\nv != 1n 11011110111101111101111011011\nv === 1.5 00000000100000000000000000000\nv === v 11111101111111111111111111111\nv == v 11111101111111111111111111111\nnull != v 0011111111111111111111111111124",
    ),
    (
        "what is true",
        r"const big = 'ab'.repeat(20), o = { valueOf() { calls++; return 1; } }, d = new Date(0), y = Symbol('y'); let calls = 0;
const vals = [undefined, null, true, false, 0, -0, NaN, 1, 1.5, 2 ** 31, '', '0', '1', 'a', big, 'ab'.repeat(20), 'x' + big, 0n, 1n, 2n ** 70n, 2n ** 70n, y, Symbol.iterator, o, {}, [], [1], d, () => 0];
const tests = ['v ? 1 : 0', '!v ? 1 : 0', '!!v === true ? 1 : 0', '(v && 1) === 1 ? 1 : 0', '(v || 7) === 7 ? 1 : 0', '(v ?? 7) === 7 ? 1 : 0'];
return tests.map((t) => { const f = new Function('v', `return ${t}`); let bits = ''; for (let n = 0; n < 4; n++) { for (let m = 0; m < 9; m++) f(n * m % 3); bits = ''; for (const v of vals) bits += f(v); } return t + ' ' + bits; }).join('\n') + calls;",
        "v ? 1 : 0 00100001110111111011111111111\n!v ? 1 : 0 11011110001000000100000000000\n!!v === true ? 1 : 0 00100001110111111011111111111\n(v && 1) === 1 ? 1 : 0 00100001110111111011111111111\n(v || 7) === 7 ? 1 : 0 11011110001000000100000000000\n(v ?? 7) === 7 ? 1 : 0 110000000000000000000000000000",
    ),
    (
        "numbers worked out, compared with what is none",
        "const f = (a, b) => { const x = a * 2, y = b - 1; return (x === y) + 2 * (x == y) + 4 * (x !== b) + 8 * (a == y); }; let s = '';
for (let i = 0; i < 40; i++) s += f(i % 5, i % 9); for (const v of [NaN, -0, 1 / 0, '3', 1.5, null, true, undefined, [4]]) s += '|' + f(v, 1) + f(0, v) + f(v, v); return s;",
        "04444444441581212124444447044444444470444444|444|1500|4411|444|444|744|4154|444|444",
    ),
    (
        "branches that come to run only later",
        "class P { constructor(k) { this.k = k; } get twice() { return this.k * 2; } up(n) { return this.k += n; } }
const f = (i, o) => { if (i < 90) return o.k; if (i === 90) return o.twice + o.up(3); if (i % 2) { o.late = i; return o.late + o.twice; } const a = [i, o.up(1)]; return a.length + a[1] + (o.none ?? 5) + Math.max(i, o.k); };
const p = new P(1); let s = 0; for (let i = 0; i < 400; i++) s += f(i, p); return [s, Object.keys(p)].join();",
        "114540,k,late",
    ),
    (
        "code that throws the first time it runs",
        "const f = (i, o) => { try { if (i > 60 && i % 7 === 0) return o.a.b.c; return i; } catch (e) { return e.message.length + (i > 200 ? o.x.y : 1); } finally { if (i === 300) o.x = { y: 9 }; } };
const o = { x: { y: 4 } }; let s = 0; for (let i = 0; i < 400; i++) s += f(i, o); return String(s);",
        "71093",
    ),
    (
        "globals that are read and stored late",
        r#"globalThis.zz1 = 5; const f = new Function('i', 'if (i < 50) return i; if (i === 50) { zz2 = 8; return zz1; } zz1 = zz1 + 1; return zz1 + zz2 + (typeof zz3 === "undefined");'); let s = 0;
for (let i = 0; i < 300; i++) s += f(i); delete globalThis.zz1; let e = ''; try { f(99); } catch (x) { e = x.message; } delete globalThis.zz2; return [s, e].join();"#,
        "35841,zz1 is not defined",
    ),
    (
        "calls that are made late, of every sort",
        "class A { constructor(k) { this.k = k; } static of(k) { return new A(k); } m() { return this.k; } } class B extends A { m() { return super.m() + 1; } } const g = (...a) => a.length, bound = g.bind(null, 1);
const f = (i) => { if (i < 70) return 1; const b = new B(i); return b.m() + A.of(i).m() + g(...[1, 2], i) + bound(i) + `${i}${b.k}`.length + [3, 1, 2].sort().indexOf(3) + (i % 3 ? parseInt('12') : g.call(null, 1, 2)); };
let s = 0; for (let i = 0; i < 300; i++) s += f(i); return String(s);",
        "90100",
    ),
    (
        "a property of objects of two shapes, their own or of a prototype",
        "class N { constructor(c) { this.c = c; } } N.prototype.contextual = false; class M extends N { constructor(c) { super(c); this.contextual = c % 3 === 0; } }
const all = Array.from({ length: 60 }, (_, i) => i % 2 ? new N(i) : new M(i)); const f = (o) => o.contextual ? o.c : -1; let s = 0;
for (let n = 0; n < 9; n++) for (const o of all) s += f(o); N.prototype.contextual = true; for (const o of all) s += f(o); all[1].contextual = false; M.prototype.q = 1; for (const o of all) s += f(o); return String(s);",
        "4278",
    ),
    (
        "a property of objects of one, two, three, four and nine shapes, one after the other",
        "const mk = (k) => { const o = {}; for (let i = 0; i < k; i++) o['p' + i] = i; o.v = k * 10; return o; }; const f = (o) => o.v, g = (o) => o.v + o.v; let out = [];
for (const n of [1, 2, 3, 4, 9]) { const os = Array.from({ length: n }, (_, k) => mk(k * 3)); let s = 0; for (let i = 0; i < 200; i++) s += f(os[i % n]) + g(os[i * 5 % n]); out.push(s); } return out.join();",
        "0,9000,17970,27000,71610",
    ),
    (
        "properties of objects that have none, or theirs in many places",
        "const wide = (n) => { const o = {}; for (let i = 0; i < n; i++) o['w' + i] = i; o.v = n; return o; }; const P = { v: 1 }, Q = Object.create(P), R = Object.create(Q); R.r = 1;
const os = [{}, wide(2), wide(40), wide(200), Object.create(null), R, [1], new Map(), () => 0, { __proto__: null, a: 1 }]; let out = [];
for (let a = 0; a < os.length; a++) for (let b = a + 1; b < os.length; b++) { const f = new Function('o', 'return o.v'); let t = ''; for (let i = 0; i < 40; i++) t = '' + f(os[i % 2 ? a : b]) + f(os[i % 3 ? a : b]); out.push(t); }
Object.prototype.v = 'z'; const f = (o) => o.v; for (let i = 0; i < 90; i++) out[i % 45] = f(os[i % 10]); delete Object.prototype.v; for (let i = 0; i < 30; i++) out.push(f(os[i % 10])); return out.join();",
        "1,z,z,z,,z,2,40,200,,1,z,z,z,,z,2,40,200,,1,z,z,z,,z,2,40,200,,1,z,z,z,,z,2,40,200,,1,z,z,z,,,2,40,200,,1,,,,,,2,40,200,,1,,,,,,2,40,200,,1,,,,",
    ),
    (
        "a prototype that is gone, of an object of a shape that is known",
        "const P = { m: 7, up() { return this.x + 1; } }, mk = (p) => { const o = { x: 1 }; Object.setPrototypeOf(o, p); return o; }, f = (o) => String(o.m).length, g = (o) => { try { return o.up(); } catch (e) { return e.message.length; } }, h = (o) => { o.n = 2; return o.n; };
const os = Array.from({ length: 300 }, () => mk(P)); let s = 0; const all = () => { for (const o of os) s += f(o) + g(o) + h(o); }; all(); all(); for (const k of [7, 200]) os[k] = mk(null); all();
const Z = Object.create(P); for (let i = 0; i < 300; i++) os[i] = mk(Z); all(); Object.setPrototypeOf(Z, null); all(); all(); return String(s);",
        "25856",
    ),
    (
        "a prototype that is gone behind a class",
        "class A { get g() { return 3; } m() { return 4; } } class B extends A {} const f = (o) => { let s = 0; for (let i = 0; i < 50; i++) { try { s += (o.g ?? 1) + (o.m ? o.m() : 9); } catch { s += 100; } } return s; }; const b = new B(); let out = [f(b), f(new B())];
Object.setPrototypeOf(B.prototype, null); out.push(f(b), f(new B())); Object.setPrototypeOf(B.prototype, { get g() { return 5; } }); out.push(f(b)); return out.join();",
        "350,350,500,500,700",
    ),
    (
        "shapes that come to have accessors",
        "let calls = 0; const a = { v: 1 }, b = { u: 0, v: 2 }, c = { t: 0, get v() { calls++; return 3; } }, d = Object.create(c); const f = (o) => o.v; let s = 0;
for (let i = 0; i < 100; i++) s += f(i % 2 ? a : b); for (let i = 0; i < 100; i++) s += f([a, b, c, d][i % 4]); Object.defineProperty(a, 'v', { get() { calls += 1000; return 50; } }); for (let i = 0; i < 100; i++) s += f([a, b][i % 2]); return [s, calls].join();",
        "2975,50050",
    ),
    (
        "values that are read only and accessors, under the same name",
        "const def = (v) => Object.defineProperty({}, 'q', v), A = def({ get() { return 5; }, configurable: true }), D = def({ value: 4, configurable: true }), S = def({ set(v) {}, configurable: true }); const f = (o) => o.q, g = (o) => o.q, k = (o) => { o.q = 1; return o.q; };
class G { static get name() { return 'got'; } } class H {} class M { static name() {} } class T { static set name(v) {} } const names = [G, H, M, T], n = (o) => o.name; let r = '';
for (let i = 0; i < 60; i++) { const a = f(i < 55 ? D : A), b = g(i % 2 ? D : i % 3 ? A : S), c = n(names[i % 4]), d = k(i % 2 ? A : D); if (i > 50) r += a + '' + b + typeof c + d; } Object.defineProperty(D, 'q', { get() { return 9; } }); return r + f(D) + g(D) + f(A);",
        "44undefined545string444string54undefinedfunction454undefined555string454string555function454undefined5995",
    ),
    (
        "methods of objects of several shapes, whose getters run once for a call",
        "let gets = 0; class A { m(x) { return x + 1; } } class B { constructor() { this.b = 1; } m(x) { return x + 2; } } class C { get m() { gets++; return (x) => x + 3; } } const os = [new A(), new B(), new C(), { m: (x) => x + 4 }];
const f = (o, x) => o.m(x); let s = 0; for (let i = 0; i < 80; i++) s += f(os[i % 2], i); for (let i = 0; i < 120; i++) s += f(os[i % 4], i); let e = ''; try { f({ m: 1 }, 1); } catch (x) { e = x.message; } return [s, gets, e].join();",
        "10720,30,o.m is not a function",
    ),
    (
        "the length of arrays, strings and others",
        "const os = [[1, 2, 3], 'four', new Uint8Array(5), { length: 6 }, (a, b) => 0, [], '', new Array(8), { length: 'x' }, {}, 7]; const out = [];
for (let a = 0; a < os.length; a++) for (let b = a; b < os.length; b += 2) { const f = new Function('o', 'let n = 0; for (let i = 0; i < 3; i++) n = o.length; return n'); let t; for (let i = 0; i < 30; i++) t = '' + f(os[i % 2 ? a : b]) + f(os[a]); out.push(t); }
const f = (o) => o.length; for (const v of [[1], [2, 3]]) for (let i = 0; i < 90; i++) f(v); for (const v of [null, undefined]) try { f(v); } catch (e) { out.push(e.message); } const big = []; big.length = 4294967295; out.push(f(big), f([1])); return out.join();",
        "33,33,33,33,33,33,44,44,44,44,44,55,55,55,55,55,66,66,66,66,22,22,22,22,00,00,00,00,00,00,88,88,xx,xx,undefinedundefined,undefinedundefined,Cannot read properties of null (reading 'length'),Cannot read properties of undefined (reading 'length'),4294967295,1",
    ),
    (
        "the length of an array that changes in a loop",
        "const f = (a) => { let n = 0; for (let i = 0; i < a.length; i++) { n += a[i]; if (a[i] % 3 === 0 && a.length < 60) a.push(i); if (a[i] % 5 === 0) a.pop(); } return n + a.length; }; let s = 0; for (let k = 0; k < 40; k++) s += f([3, 1, 5, 6, k]); return String(s);",
        "1950",
    ),
    (
        "the last element taken from an array, and from what is like one",
        "const a = []; let s = 0; for (let r = 0; r < 60; r++) { for (let i = 0; i < 20; i++) a.push(r * i); while (a.length > r % 4) s += a.pop(); } const h = [1, , 3, ,]; s += '|' + [h.pop(), h.pop(), h.pop(), h.length, h.pop(), h.pop(), h.length];
Array.prototype[1] = 'p'; const q = [0, , ]; q.length = 2; s += '|' + [q.pop(), q.length, 1 in q]; delete Array.prototype[1]; const like = { length: 3, 2: 'x' }; s += '|' + [[].pop.call(like), like.length, 2 in like, Object.keys(like)];
const fr = Object.freeze([1, 2]); try { fr.pop(); } catch (e) { s += e.constructor.name; } s += fr.length; const ro = [1, 2, 3]; Object.defineProperty(ro, 'length', { writable: false }); try { ro.pop(); } catch (e) { s += e.constructor.name; } s += '|' + ro.length + ro; const seal = Object.defineProperty([1, 2], 1, { configurable: false }); try { seal.pop(); } catch (e) { s += e.constructor.name; } return s + seal;",
        "336300|,3,,1,1,,0|p,1,true|x,2,false,lengthTypeError2TypeError|31,2,TypeError1,2",
    ),
    (
        "elements that are deleted, last and others, and pushed again",
        "const a = [1, 2, 3, 4, 5]; const t = []; for (let i = 0; i < 40; i++) { delete a[a.length - 1]; t.push(a.length, a.at(-1), 4 in a); a[a.length - 1] = i; if (i % 4 === 0) { delete a[1]; a.length = 3; a.push(9, i); } t.push(a.reduce((x, y) => x + y), Object.keys(a).join('')); }
const s = [7, 8]; s.extra = 1; delete s[1]; s.push(5); t.push(s.length, 1 in s, s.extra, JSON.stringify(s)); class L extends Array {} const l = L.from([1, 2, 3]); delete l[2]; t.push(l.length, l.pop(), l.pop(), l.length, l instanceof L); return t.join();",
        "5,,false,13,0234,5,,false,14,0234,5,,false,15,0234,5,,false,16,0234,5,,false,17,0234,5,,false,18,0234,5,,false,19,0234,5,,false,20,0234,5,,false,21,0234,5,,false,22,0234,5,,false,23,0234,5,,false,24,0234,5,,false,25,0234,5,,false,26,0234,5,,false,27,0234,5,,false,28,0234,5,,false,29,0234,5,,false,30,0234,5,,false,31,0234,5,,false,32,0234,5,,false,33,0234,5,,false,34,0234,5,,false,35,0234,5,,false,36,0234,5,,false,37,0234,5,,false,38,0234,5,,false,39,0234,5,,false,40,0234,5,,false,41,0234,5,,false,42,0234,5,,false,43,0234,5,,false,44,0234,5,,false,45,0234,5,,false,46,0234,5,,false,47,0234,5,,false,48,0234,5,,false,49,0234,5,,false,50,0234,5,,false,51,0234,5,,false,52,0234,3,false,1,[7,null,5],3,,2,1,true",
    ),
];

#[test]
fn they_do_what_they_do_in_v8() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled soon", Some(2)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (what, body, want) in CASES {
                let text = format!("globalThis.got = new Function({body:?})()");
                js.eval(&Source { text: &text, file: "sites.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            }
        });
    }
}
