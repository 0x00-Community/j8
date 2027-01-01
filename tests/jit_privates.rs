//! Private names of classes: kept with the properties of an object, read and stored through the caches of the interpreter and by machine code, and
//! shown by nothing that lists properties; what is expected is what V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the body of a function and what it gives.
const CASES: [(&str, &str, &str); 15] = [
    (
        "fields of classes made again and again by the same code, more of them than a cache learns of",
        "const make = (k) => class { #v = k; #w; constructor(w) { this.#w = w; } get(o) { return o.#v * 1000 + o.#w; } set(w) { this.#w = w; return this; } static has(o) { return #w in o; } };
const cs = Array.from({ length: 12 }, (_, k) => make(k)), os = cs.map((C, k) => new C(k)); let s = 0, wrong = 0;
for (let i = 0; i < 600; i++) { const a = os[i % 12], b = os[i * 7 % 12]; s += a.set(i).get(a); if (cs[i % 12].has(b) !== (a === b)) s += 1e6; try { s += a.get(b); } catch (e) { wrong++; } }
return [s, wrong].join();",
        "5069400,300",
    ),
    (
        "one object with the same private name of two classes of the same code",
        "const mix = (B, k) => class extends B { #x = k; sum() { return this.#x + (super.sum?.() ?? 0); } put(v) { super.put?.(v * 10); this.#x = v; return this; } };
const A = mix(Object, 1), B = mix(A, 2), D = mix(B, 3); const a = new A(), d = new D(); let s = 0;
for (let i = 0; i < 400; i++) s += d.put(i).sum() * 3 + a.put(i).sum() + new D().sum();
return String(s);",
        "26655600",
    ),
    (
        "names no listing shows",
        "class P { #a = 1; b = 2; #c = 3; 7 = 8; get sum() { return this.#a + this.#c; } }
const all = (o) => [Object.keys(o), Object.getOwnPropertyNames(o), Reflect.ownKeys(o).length, JSON.stringify(o), JSON.stringify({ ...o }), Object.keys(Object.assign({}, o)), Object.entries(o).length, (() => { let t = ''; for (const k in o) t += k; return t; })(), Object.getOwnPropertySymbols(o).length, Object.keys(Object.getOwnPropertyDescriptors(o))].join('|');
let last = ''; const p = new P(); for (let i = 0; i < 300; i++) last = all(p);
const before = last; delete p.b; p.z = 1; return [before, all(p), p.sum].join(' / ');",
        r#"7,b|7,b|2|{"7":8,"b":2}|{"7":8,"b":2}|7,b|2|7b|0|7,b / 7,z|7,z|2|{"7":8,"z":1}|{"7":8,"z":1}|7,z|2|7z|0|7,z / 4"#,
    ),
    (
        "a field that is there already, in compiled code",
        "class R { constructor(o) { return o; } } class F extends R { #a = 1; static get(o) { return o.#a; } static add(o) { return ++o.#a; } }
const seen = []; let n = 0; for (let i = 0; i < 300; i++) { const o = { i }; new F(o); F.add(o); n += F.get(o); if (i > 297) { try { new F(o); } catch (e) { seen.push(e.message); } n += F.get(o); } }
return [n, seen].join();",
        "604,Cannot initialize #a twice on the same object,Cannot initialize #a twice on the same object",
    ),
    (
        "objects that do not have the name, before and after",
        r"class A { #x = 1; static get(o) { return o.#x; } static set(o, v) { o.#x = v; return v; } static has(o) { return #x in o; } }
const a = new A(), at = (f) => { try { return f(); } catch (e) { return e.constructor.name + ':' + e.message; } }; let s = 0;
for (let i = 0; i < 400; i++) s += A.get(a) + A.set(a, i) + A.has(a);
const out = [s]; for (const o of [{}, [], null, undefined, 5, 'x', Symbol.iterator, () => 0, Object.create(a), new Proxy(a, {})]) out.push(at(() => A.get(o)), at(() => A.set(o, 1)), at(() => A.has(o)));
return out.join('\n');",
        "159602\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nfalse\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nfalse\nTypeError:Cannot read properties of null (reading '#x')\nTypeError:Cannot set properties of null (setting '#x')\nTypeError:Cannot use 'in' operator to search for '#x' in null\nTypeError:Cannot read properties of undefined (reading '#x')\nTypeError:Cannot set properties of undefined (setting '#x')\nTypeError:Cannot use 'in' operator to search for '#x' in undefined\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nTypeError:Cannot use 'in' operator to search for '#x' in 5\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nTypeError:Cannot use 'in' operator to search for '#x' in x\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nTypeError:Cannot use 'in' operator to search for '#x' in Symbol(Symbol.iterator)\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nfalse\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nfalse\nTypeError:Cannot read private member #x from an object whose class did not declare it\nTypeError:Cannot write private member #x to an object whose class did not declare it\nfalse",
    ),
    (
        "objects that never leave the code that makes them",
        "class V { #x; #y; constructor(x, y) { this.#x = x; this.#y = y; } add(o) { return new V(this.#x + o.#x, this.#y + o.#y); } get len() { return this.#x * this.#y; } has(o) { return #y in o; } }
const f = (n) => { let v = new V(0, 1); for (let i = 0; i < n; i++) { v = v.add(new V(1, 2)); if (!v.has(v)) return 'no'; } return v.len; }; let s = 0; for (let i = 0; i < 60; i++) s += f(i);
return String(s);",
        "142190",
    ),
    (
        "code left while an object is being made",
        "let hook = null; class A { #a = 1; #b = hook?.(this) ?? 2; #c = this.#a + this.#b; #d = { c: this.#c }; static show(o) { return [o.#a, o.#b, o.#c, o.#d.c].join(''); } static part(o) { return #a in o && !(#b in o) && o.#a; } }
const out = []; for (let i = 0; i < 400; i++) { if (i === 390) hook = (o) => A.part(o) ? 5 : 9; const s = A.show(new A()); if (i % 130 === 0 || i > 388 && i < 393) out.push(s); }
return out.join();",
        "1233,1233,1233,1233,1566,1566,1566",
    ),
    (
        "private names of arrays, functions, errors, maps, typed arrays, boxes and proxies",
        "class R { constructor(o) { return o; } } class F extends R { #v = 3; static bump(o) { return o.#v += 1; } static has(o) { return #v in o; } }
const os = [[1, 2], function f() {}, new Error('e'), new Map(), new Uint8Array(2), new String('ab'), new Proxy({}, { get() { throw 1; }, has() { throw 2; }, defineProperty() { throw 3; }, set() { throw 4; } }), new Date(0), /x/g, Object.create(null), (function () { return arguments; })(1)];
for (const o of os) new F(o); let s = 0; for (let i = 0; i < 440; i++) { const o = os[i % 11]; s += F.bump(o) + F.has(o); }
return [s, os.slice(0, 2).map((o) => Object.getOwnPropertyNames(o).join()), Reflect.ownKeys(os[6]).length, os[0].length, os[4].join(), os[8].exec('x')[0]].join('|');",
        "10780|0,1,length,length,name,prototype|0|2|0,0|x",
    ),
    (
        "private methods, accessors and statics, with their brands",
        "class A { #n = 0; #m(k) { this.#n += k; return this; } get #g() { return this.#n; } set #g(v) { this.#n = v * 2; } static #s = 1; static #t() { return ++this.#s; } static next() { return this.#t(); } run(k) { this.#m(k).#m(1); this.#g = this.#g + 1; this.#n %= 1000; return this.#g; } static is(o) { return #m in o && #g in o; } }
const a = new A(); let s = 0; for (let i = 0; i < 400; i++) s += a.run(i) + A.next() + A.is(a) + A.is({}); let e; try { class B extends A {} B.next(); } catch (x) { e = x.constructor.name; }
return [s, e].join();",
        "281700,TypeError",
    ),
    (
        "an object that refers to itself",
        "class N { #self = this; #next = null; #k; constructor(k) { this.#k = k; } link(o) { this.#next = o; return this; } sum() { let s = 0; for (let n = this.#self; n; n = n.#next) s += n.#k; return s; } }
let t = 0; for (let i = 0; i < 300; i++) t += new N(i).link(new N(1).link(new N(2))).sum(); return String(t);",
        "45750",
    ),
    (
        "more private names than a shape has room for",
        "const n = 80, C = new Function(`return class { ${Array.from({ length: n }, (_, i) => `#f${i} = ${i};`).join(' ')} sum() { return ${Array.from({ length: n }, (_, i) => `this.#f${i}`).join(' + ')}; } up() { ${Array.from({ length: n }, (_, i) => `this.#f${i}++;`).join(' ')} return this; } }`)();
const c = new C(); let s = 0; for (let i = 0; i < 200; i++) s += c.up().sum() + new C().sum(); c.q = 1; return [s, Object.keys(c)].join();",
        "2872000,q",
    ),
    (
        "objects that take no more properties or changed ones",
        "class A { #x = 1; y = 1; up() { return ++this.#x; } } const a = Object.freeze(new A()), b = Object.seal(new A()), c = Object.preventExtensions(new A()); let s = 0;
for (let i = 0; i < 300; i++) { s += a.up() + b.up() + c.up(); try { 'use strict'; a.y = 5; } catch {} } return [s, a.y, Object.isFrozen(a), Object.isSealed(b), Object.isExtensible(c)].join();",
        "136350,1,true,true,false",
    ),
    (
        "property names that are text with characters for private use",
        r"class A { #x = 1; get() { return this.#x; } } const a = new A(), names = ['\u{10F800}\u{10FC00}\x01', '\ud800\udc00', '\udc00\ud800', '\u{10F800}', '\u{10FC00}x']; names.forEach((n, i) => a[n] = i);
let s = 0; for (let i = 0; i < 300; i++) s += a.get() + a[names[i % 5]]; return [s, Object.keys(a).map((k) => [...k].map((c) => c.codePointAt().toString(16)).join('.'))].join();",
        "900,10f800.10fc00.1,10000,dc00.d800,10f800,10fc00.78",
    ),
    (
        "fields whose values come from elsewhere",
        "const log = []; class A { #f = () => this.#g; #g = log.push('g'); #h = this.#f(); #fn = function () {}; #cl = class {}; names() { return [this.#fn.name, this.#cl.name, this.#f.name, this.#h].join(); } }
let last; for (let i = 0; i < 300; i++) last = new A().names(); return last;",
        "#fn,#cl,#f,300",
    ),
    (
        "updates, chains and patterns",
        "class A { #n = 0; #o = { p: [1] }; go(k) { this.#n += k; this.#n++; --this.#n; this.#n ||= 1; this.#n &&= this.#n % 97; this.#n ??= 3; [this.#o.p[0], this.#n] = [this.#n, this.#o.p[0]]; ({ a: this.#n = 4 } = { a: k % 5 ? k : undefined }); return this?.#o?.p[0] + this.#n; } static no(o) { return o?.#n; } }
const a = new A(); let s = 0; for (let i = 0; i < 400; i++) s += a.go(i); return [s, A.no(null), A.no(undefined)].join();",
        "83106,,",
    ),
];

#[test]
fn private_names_do_what_they_do_in_v8() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled soon", Some(2)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (what, body, want) in CASES {
                let text = format!("globalThis.got = new Function({body:?})()");
                js.eval(&Source { text: &text, file: "privates.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            }
        });
    }
}
