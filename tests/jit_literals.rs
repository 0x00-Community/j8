//! Array literals and what literals and classes define under keys worked out are the same interpreted and in machine code.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// The body of a function of `i`, and what it returns for 3.
const BODIES: [(&str, &str); 11] = [
    ("return [].length", "0"),
    ("const a = []; a.push(i); return a.join()", "3"),
    ("return [1, 'b', null, true, undefined, -0.5].map(String).join()", "1,b,null,true,undefined,-0.5"),
    ("const a = [1, , 3]; return a.length + ':' + (1 in a) + ':' + a.join('-')", "3:false:1--3"),
    ("return [i, i + 1, [i]].join()", "3,4,3"),
    ("const a = [1, 2], b = [1, 2]; a[0] = i; return a.join() + '|' + b.join()", "3,2|1,2"),
    ("const o = { ['k' + i]: i, [i]: 'n' }; return Object.keys(o).join() + o[3] + o.k3", "3,k3n3"),
    ("return { ['f' + i]: function () {}, ['g']: () => 1 }['f' + i].name", "f3"),
    ("class A { ['m' + i]() { return i; } static ['s']() { return 2; } } return new A()['m' + i]() + A.s() + Object.keys(A.prototype).length", "5"),
    ("try { return { [{ toString() { throw 'thrown ' + i; } }]: 1 }; } catch (e) { return e; }", "thrown 3"),
    ("const o = { ['__proto__']: null, a: 1 }; return Object.keys(o).join() + (Object.getPrototypeOf(o) === Object.prototype)", "__proto__,atrue"),
];

#[test]
fn literals_are_made_right() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &Builtins);
            for (body, want) in BODIES {
                let text = format!("globalThis.got = (() => {{ const f = (i) => {{ {body} }}; let r; for (let k = 0; k < 200; k++) r = f(3); return String(r); }})()");
                js.eval(&Source { text: &text, file: "literal.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{body}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{body}, {how}");
                });
            }
        });
    }
}

/// An object made in a function of `i` that gets properties on some of its paths only; and what the function returns for 0 to 3 and 396 to 399.
const PATHS: [(&str, &str, &str); 16] = [
    ("a property on one path", "const o = { a: 1 }; if (i & 1) o.b = i; return o", r#"{"a":1} {"a":1,"b":1} {"a":1} {"a":1,"b":3} {"a":1} {"a":1,"b":397} {"a":1} {"a":1,"b":399}"#),
    ("another on each", "const o = {}; if (i & 1) o.b = i; else o.c = -i; return o", r#"{"c":0} {"b":1} {"c":-2} {"b":3} {"c":-396} {"b":397} {"c":-398} {"b":399}"#),
    (
        "the same two in another order",
        "const o = {}; if (i & 1) { o.a = 1; o.b = i; } else { o.b = i; o.a = 1; } return o",
        r#"{"b":0,"a":1} {"a":1,"b":1} {"b":2,"a":1} {"a":1,"b":3} {"b":396,"a":1} {"a":1,"b":397} {"b":398,"a":1} {"a":1,"b":399}"#,
    ),
    (
        "the same on both",
        "const o = { a: 1 }; if (i & 1) o.b = i; else o.b = -i; return o",
        r#"{"a":1,"b":0} {"a":1,"b":1} {"a":1,"b":-2} {"a":1,"b":3} {"a":1,"b":-396} {"a":1,"b":397} {"a":1,"b":-398} {"a":1,"b":399}"#,
    ),
    ("another value", "const o = { a: 1 }; if (i & 1) o.a = i; return o", r#"{"a":1} {"a":1} {"a":1} {"a":3} {"a":1} {"a":397} {"a":1} {"a":399}"#),
    (
        "three paths",
        "const o = { a: 1 }; switch (i % 3) { case 0: o.b = i; break; case 1: o.c = i; o.d = 1; break; } return o",
        r#"{"a":1,"b":0} {"a":1,"c":1,"d":1} {"a":1} {"a":1,"b":3} {"a":1,"b":396} {"a":1,"c":397,"d":1} {"a":1} {"a":1,"b":399}"#,
    ),
    (
        "inside another object",
        "const p = { x: i }, o = { p }; if (i & 1) p.y = i; return [o, p, o.p === p]",
        r#"[{"p":{"x":0}},{"x":0},true] [{"p":{"x":1,"y":1}},{"x":1,"y":1},true] [{"p":{"x":2}},{"x":2},true] [{"p":{"x":3,"y":3}},{"x":3,"y":3},true] [{"p":{"x":396}},{"x":396},true] [{"p":{"x":397,"y":397}},{"x":397,"y":397},true] [{"p":{"x":398}},{"x":398},true] [{"p":{"x":399,"y":399}},{"x":399,"y":399},true]"#,
    ),
    ("that a closure sees", "const o = { a: 1 }; const f = () => o; if (i & 1) o.b = i; return f()", r#"{"a":1} {"a":1,"b":1} {"a":1} {"a":1,"b":3} {"a":1} {"a":1,"b":397} {"a":1} {"a":1,"b":399}"#),
    ("read after they met", "let o = { a: 1 }; if (i & 1) o.b = i; const s = o.b; o = null; return s", r" 1  3  397  399"),
    (
        "and one more after",
        "const o = { a: 1 }; if (i & 1) o.b = i; o.z = 9; return o",
        r#"{"a":1,"z":9} {"a":1,"b":1,"z":9} {"a":1,"z":9} {"a":1,"b":3,"z":9} {"a":1,"z":9} {"a":1,"b":397,"z":9} {"a":1,"z":9} {"a":1,"b":399,"z":9}"#,
    ),
    ("used by a call only", "const o = { a: 1 }; if (i & 1) o.b = i; return Object.keys(o).length", "1 2 1 2 1 2 1 2"),
    (
        "in a loop",
        "const o = { n: 0 }; for (let k = 0; k < 4; k++) if (k === (i & 7)) o.b = k; else o.n += k; return o",
        r#"{"n":6,"b":0} {"n":5,"b":1} {"n":4,"b":2} {"n":3,"b":3} {"n":6} {"n":6} {"n":6} {"n":6}"#,
    ),
    ("where the other path leaves", "const o = { a: 1 }; if (i & 1) o.b = i; else return 7; return o.b", "7 1 7 3 7 397 7 399"),
    (
        "in an expression",
        "const o = { a: 1 }; const w = i & 1 && (o.b = i); return [w, o]",
        r#"[0,{"a":1}] [1,{"a":1,"b":1}] [0,{"a":1}] [3,{"a":1,"b":3}] [0,{"a":1}] [397,{"a":1,"b":397}] [0,{"a":1}] [399,{"a":1,"b":399}]"#,
    ),
    (
        "by a constructor",
        "class P { constructor(c) { this.a = 1; if (c) this.b = c; } } return new P(i & 1)",
        r#"{"a":1} {"a":1,"b":1} {"a":1} {"a":1,"b":1} {"a":1} {"a":1,"b":1} {"a":1} {"a":1,"b":1}"#,
    ),
    (
        "by a constructor that returns early",
        "class P { a = 1; constructor(c) { if (c) { this.b = c; return; } this.c = 2; } } return new P(i & 1)",
        r#"{"a":1,"c":2} {"a":1,"b":1} {"a":1,"c":2} {"a":1,"b":1} {"a":1,"c":2} {"a":1,"b":1} {"a":1,"c":2} {"a":1,"b":1}"#,
    ),
];

/// Objects of a function of `i` that have each other, and some that don't; each function returns whether they are right.
const CIRCLES: [(&str, &str); 10] = [
    ("two objects that have each other", "const a = {}, b = { a }; a.b = b; kept = b; return kept.a.b === b && kept.a === a"),
    ("one that has itself", "const o = { x: i }; o.o = o; kept = o; return kept.o.o === o && o.o.x === i"),
    ("three in a circle", "const a = { x: i }, b = { a }, c = { b }; a.c = c; kept = a; return kept.c.b.a === a && a.c === c && c.b.a.x === i"),
    ("a circle closed by changing a property", "const a = { n: 0 }, b = { a }; a.n = b; kept = b; return b.a.n === b && a.n.a === a"),
    ("a circle closed on one path", "const a = {}, b = { a }; if (i & 1) a.b = b; kept = b; return b.a.b === (i & 1 ? b : undefined) && b.a === a"),
    ("a circle through an array", "const o = {}; o.all = [o]; kept = o; return kept.all[0] === o"),
    ("a circle through a closure", "const o = {}; o.me = () => o; kept = o; return kept.me() === o"),
    ("a circle in a loop", "let o = { k: -1 }; o.o = o; for (let k = 0; k < 3; k++) { const p = { k, o }; o.o = p; o = p; } kept = o; return o.k === 2 && o.o.k === 1 && o.o.o === o"),
    ("a chain and no circle", "const a = {}, b = { a }, c = { b }; b.x = a; kept = c; return c.b.a === a && c.b.x === a && Object.keys(a).length === 0"),
    ("the same twice and no circle", "const a = { x: i }, b = { a }; b.c = a; kept = b; return b.a === b.c && b.a.x === i"),
];

/// Objects that a variable of a closure and another variable have, on some paths the same one.
const SHARED: [(&str, &str); 11] = [
    ("a closure changes one that two variables have", "let o = {}, q = {}; if (i & 1) q = o; (() => { q.a = i; })(); kept = [o, q]; return q.a === i && o.a === (i & 1 ? i : undefined)"),
    ("and the one that two variables have on the other path", "let o = {}; const q = {}; if (i & 1) o = q; (() => { o.a = i; })(); kept = [o, q]; return o.a === i && q.a === (i & 1 ? i : undefined)"),
    (
        "a closure's variable and another have one object",
        "let o = { a: i }, q = { a: i }; const set = v => { o.a = v; }; if (i & 1) q = o; else o.b = 1; kept = [o, q]; set(-1); return (o === q) === ((i & 1) === 1) && q.a === (i & 1 ? -1 : i)",
    ),
    (
        "it gets another object on one path",
        "let o = { a: i }; const q = o, get = () => o; if (i & 1) o = { b: i }; else o.c = 1; kept = get; return (get() === q) === ((i & 1) === 0) && q.c === (i & 1 ? undefined : 1)",
    ),
    (
        "on three paths",
        "let o = { a: i, b: 2 }, q = { a: i, b: 2 }; const p = { c: 1 }, get = () => o; switch (i % 4) { case 0: q.a = { a: i }; break; case 1: q = o; q.a = -i; case 2: o.b = p; } kept = [o, q, get]; q.z = 1; return (get().z === 1) === (i % 4 === 1) && kept[0] === get()",
    ),
    ("an object a loop makes has one from before it", "const q = {}; let p = null; for (let k = 0; k < 3; k++) p = { b: q }; q.c = i; kept = [p, q]; return p.b === q && p.b.c === i"),
    ("two deep", "const q = {}; let p = null; for (let k = 0; ; k++) { if (k > 2) break; p = { b: { q } }; } q.c = i; kept = [p, q]; return p.b.q === q && p.b.q.c === i"),
    (
        "and a closure has it",
        "const q = {}; let p = null; const get = () => p; for (let k = 0; k < 3; k++) p = { b: q, k }; q.c = i; kept = [q, get]; return get().b === q && get().b.c === i && get().k === 2",
    ),
    (
        "an object of each round",
        "let p = null, was = null; for (let k = 0; k < 3; k++) { const q = { k }; was = p; p = { b: q }; } kept = [p, was]; return p.b !== was.b && p.b.k === 2 && was.b.k === 1",
    ),
    (
        "a loop between a closure's variable and another",
        "let o = { a: i }; const q = o, get = () => o; let n = 0; const add = () => { n++; }; for (let k = 0; ; k++) { if (k > 2) break; q.a += k; if (k === 1) add(); } kept = [q, get]; return get() === q && q.a === i + 3 && n === 1",
    ),
    ("two objects stay two", "let o = { a: i }, q = { a: i }; const get = () => o; if (i & 1) o.b = 1; else q.b = 1; kept = [o, q]; q.a = -1; return o !== q && get().a === i"),
];

/// Objects not allocated yet that a loop gives to other variables, and two that stay two.
const ROUNDS: [(&str, &str); 28] = [
    ("one gets the other", "let p = { a: 1 }, q = { a: 1 }; for (let k = 0; ; k++) { if (k >= (i & 3)) break; p = q; } kept = [p, q]; return (p === q) === (i & 3) > 0"),
    ("and is changed through it", "let p = { a: 1 }, q = { a: 1 }; for (let k = 0; ; k++) { if (k >= (i & 3)) break; p = q; } q.a = 9; kept = [p, q]; return p.a === (i & 3 ? 9 : 1)"),
    ("and is changed in the loop", "let p = { a: 0 }, q = { a: 0 }; for (let k = 0; k < (i & 3); k++) { p = q; p.a++; } kept = [p, q]; return q.a === (i & 3) && (p === q) === (i & 3) > 0"),
    ("in one of the rounds", "let p = { a: 1 }, q = { a: 1 }; for (let k = 0; k < 3; k++) if (k === (i & 3)) p = q; kept = [p, q]; return (p === q) === (i & 3) < 3"),
    (
        "they change places",
        "let p = { a: 1 }, q = { a: 2 }; const was = p; for (let k = 0; k < (i & 3); k++) { const t = p; p = q; q = t; } kept = [p, q]; return p !== q && (p === was) === ((i & 1) === 0) && p.a + q.a === 3 && p.a === 1 + (i & 1)",
    ),
    (
        "three change places",
        "let p = { a: 0 }, q = { a: 1 }, r = { a: 2 }; for (let k = 0; k < (i & 3); k++) { const t = p; p = q; q = r; r = t; } kept = [p, q, r]; return p !== q && q !== r && p !== r && p.a === (i & 3) % 3 && q.a === ((i & 3) + 1) % 3",
    ),
    (
        "three become one after the other",
        "let p = { a: 0 }, q = { a: 0 }, r = { a: 0 }; for (let k = 0; k < (i & 3); k++) { p = q; q = r; } r.a = 5; kept = [p, q, r]; return (q === r) === (i & 3) > 0 && (p === r) === (i & 3) > 1 && p.a === ((i & 3) > 1 ? 5 : 0)",
    ),
    (
        "they have each other",
        "let p = { a: null }, q = { a: null }; p.a = q; q.a = p; for (let k = 0; k < (i & 3); k++) p = q; kept = [p, q]; return i & 3 ? p === q && p.a !== q && p.a.a === q : p !== q && p.a === q && q.a === p",
    ),
    (
        "another has one of them",
        "const p = { a: 1 }, q = { a: 1 }, r = { b: p }; for (let k = 0; k < (i & 3); k++) r.b = q; q.a = 7; kept = [p, q, r]; return (r.b === q) === (i & 3) > 0 && r.b.a === (i & 3 ? 7 : 1) && p.a === 1",
    ),
    (
        "a closure has one",
        "let p = { a: 1 }; const q = { a: 1 }, get = () => p; for (let k = 0; k < (i & 3); k++) p = q; q.a = 7; kept = [q, get]; return (get() === q) === (i & 3) > 0 && get().a === (i & 3 ? 7 : 1)",
    ),
    (
        "a closure has both",
        "let p = { a: 1 }, q = { a: 1 }; const get = () => p, other = () => q; for (let k = 0; k < (i & 3); k++) p = q; q.a = 7; kept = [get, other]; return (get() === other()) === (i & 3) > 0 && get().a === (i & 3 ? 7 : 1)",
    ),
    (
        "a loop in a loop",
        "let p = { a: 1 }, q = { a: 1 }, n = 0; for (let j = 0; j < (i & 3); j++) { p = q; for (let k = 0; k < 3; k++) { p.a = ++n; } } kept = [p, q]; return (p === q) === (i & 3) > 0 && q.a === ((i & 3) * 3 || 1)",
    ),
    ("in the inner loop", "let p = { a: 1 }, q = { a: 1 }; for (let j = 0; j < 2; j++) for (let k = 0; k < (i & 3); k++) p = q; q.a = 7; kept = [p, q]; return p.a === (i & 3 ? 7 : 1)"),
    (
        "left on the way",
        "let p = { a: 1 }, q = { a: 1 }; for (let k = 0; k < 3; k++) { if (k === (i & 3)) break; p = q; if (k === 2) break; p.a = k; } q.a = 7; kept = [p, q]; return (p === q) === (i & 3) > 0 && p.a === (i & 3 ? 7 : 1)",
    ),
    (
        "left by an exception",
        "let p = { a: 1 }, q = { a: 1 }; try { for (let k = 0; ; k++) { if (k >= (i & 3)) throw k; p = q; } } catch (e) { q.a = 7; kept = [p, q]; return e === (i & 3) && p.a === (i & 3 ? 7 : 1); }",
    ),
    (
        "entered on the way",
        "let p = { a: 1 }, q = { a: 1 }; for (let k = 0; k < 120; k++) if (k === 100 + (i & 3) * 10) p = q; q.a = 7; kept = [p, q]; return (p === q) === (i & 3) < 2 && p.a === ((i & 3) < 2 ? 7 : 1)",
    ),
    (
        "a new one for both in each round",
        "let p = { a: 0 }, q = { a: 0 }; for (let k = 0; k < (i & 3); k++) p = q = { a: k }; q.a = 7; kept = [p, q]; return (p === q) === (i & 3) > 0 && p.a === (i & 3 ? 7 : 0)",
    ),
    (
        "a new one for each in each round",
        "let p = { a: 0 }, q = p; for (let k = 0; k < (i & 3); k++) { p = { a: k }; q = { a: k }; } q.a = 7; kept = [p, q]; return (p === q) === ((i & 3) === 0) && p.a === (i & 3 ? (i & 3) - 1 : 7)",
    ),
    (
        "the one from the round before",
        "let p = { a: -1 }, q = { a: -2 }; for (let k = 0; k < (i & 3); k++) { p = q; q = { a: k }; } kept = [p, q]; return p !== q && q.a === ((i & 3) || -1) - 1 && p.a === [-1, -2, 0, 1][i & 3]",
    ),
    (
        "one that is there already gets one that is not",
        "let r = { a: 0 }; kept = r; const p = { a: 1 }; for (let k = 0; k < (i & 3); k++) r = p; const same = r === p; p.a = 7; return same === (i & 3) > 0 && r.a === (i & 3 ? 7 : 0)",
    ),
    (
        "one from outside gets it",
        "let r = seen(() => ({ a: 0 })); const p = { a: 1 }; for (let k = 0; k < (i & 3); k++) { r = p; r.a++; } const same = r === p; p.a += 7; return same === (i & 3) > 0 && r.a === (i & 3 ? 8 + (i & 3) : 0)",
    ),
    (
        "a property of one that is there gets it",
        "const h = { r: null }; kept = h; const p = { a: 1 }; for (let k = 0; k < (i & 3); k++) h.r = p; const same = h.r === p; p.a = 7; return same === (i & 3) > 0 && (i & 3 ? h.r.a === 7 : h.r === null)",
    ),
    (
        "a variable of a closure that is there gets it",
        "let r = { a: 0 }; const get = () => r; kept = get; seen(get); const p = { a: 1 }; for (let k = 0; k < (i & 3); k++) r = p; const same = get() === p; p.a = 7; return same === (i & 3) > 0 && get().a === (i & 3 ? 7 : 0)",
    ),
    (
        "it gets it before there is a new one",
        "let r = { a: -1 }, p = { a: 5 }; kept = r; for (let k = 0; k < (i & 3); k++) { r = p; p = { a: k }; } const same = r === p; p.a = 7; return !same && r.a === [-1, 5, 0, 1][i & 3]",
    ),
    (
        "two variables of closures get to have one",
        "let p = { a: 1, b: null }; const o = { a: 1 }; let q = o; const get = () => q, other = () => p; for (let k = 0; k < (i & 3); k++) p = q; q.a = 7; kept = [get, other]; return (get() === other()) === (i & 3) > 0 && other().a === (i & 3 ? 7 : 1)",
    ),
    (
        "and one of each round",
        "let o = { a: 1 }, p = { a: 1 }; const get = () => o, other = () => p; for (let k = 0; k < (i & 3); k++) { p = { a: k }; o = p; } o.a = 7; kept = [get, other]; return (get() === other()) === (i & 3) > 0 && p.a === (i & 3 ? 7 : 1)",
    ),
    (
        "variables of closures change places",
        "let o = { a: 1 }, p = { a: 2, b: null }; const get = () => o, other = () => p; for (let k = 0; k < (i & 3); k++) { const t = o; o = p; p = t; } kept = [get, other]; return o !== p && get().a === 1 + (i & 1) && other().a === 2 - (i & 1)",
    ),
    ("two stay two", "const p = { a: 0 }, q = { a: 0 }; for (let k = 0; k < (i & 3); k++) { p.a++; q.a += 2; } kept = [p, q]; return p !== q && p.a === (i & 3) && q.a === (i & 3) * 2"),
];

/// Ways out of a loop that changes a variable a closure has, which was read before the loop.
const LEAVES: [(&str, &str); 11] = [
    ("break", "let n = 0; const get = () => n; seen(get); const was = n; for (let k = 0; ; k++) { if (k >= 3) break; n = n + 1; } return get() === 3 && was === 0"),
    (
        "a call before each change",
        "let n = 0, sum = 0; const get = () => n; seen(get); const was = n; for (let k = 0; k < 4; k++) { sum += seen(get); n = n + 1; } return sum === 6 && was === 0 && get() === 4",
    ),
    (
        "an exception",
        "let n = 0; const get = () => n; seen(get); const was = n; try { for (let k = 0; ; k++) { if (k > 2) throw k; n = n + 1; } } catch (e) { return get() === 3 && e === 3 && was === 0; }",
    ),
    (
        "a label further out",
        "let n = 0; const get = () => n; seen(get); const was = n; outer: for (let j = 0; j < 2; j++) for (let k = 0; ; k++) { if (k > 1) continue outer; n = n + 1; } return get() === 4 && was === 0",
    ),
    (
        "a switch",
        "let n = 0; const get = () => n; seen(get); const was = n; for (let k = 0; k < 4; k++) { switch (k & 3) { case 3: break; default: n = n + 1; } if (k === 3) break; } return get() === 3 && was === 0",
    ),
    ("return", "let n = 0; const get = () => n; seen(get); const was = n; (() => { if (n < 0) return; for (let k = 0; ; k++) { if (k > 2) return; n = n + 1; } })(); return get() === 3 && was === 0"),
    (
        "yield",
        "let n = 0; const get = () => n; seen(get); const g = (function* () { if (n < 0) return; for (let k = 0; k < 3; k++) { yield get(); n = n + 1; } })(); return [...g].join() === '0,1,2' && get() === 3",
    ),
    ("an object", "let o = { k: -1 }; const get = () => o; seen(get); const was = o; for (let k = 0; ; k++) { if (k > 2) break; o = { k }; } return get().k === 2 && was.k === -1"),
    (
        "a value of another type",
        "let n = 0; const get = () => n; seen(get); const was = n; for (let k = 0; ; k++) { if (k > 2) break; n = i === 398 ? 'x' + k : n + 1; } return get() === (i === 398 ? 'x2' : 3) && was === 0",
    ),
    (
        "a change by what it calls",
        "let n = 0; const get = () => n, inc = () => { n++; }; seen(get); const was = n; for (let k = 0; ; k++) { if (k > 2) break; seen(inc); } return get() === 3 && n === 3 && was === 0",
    ),
    ("no change", "let n = i; const get = () => n; seen(get); let sum = 0; for (let k = 0; ; k++) { if (k > 2) break; sum += n; } return sum === 3 * i && get() === i"),
];

/// Objects in objects, not allocated yet where machine code gives the function back to the interpreter.
const EXITS: [(&str, &str); 8] = [
    ("an object with another in it", "const q = { z: i }; for (let h = 0; h < 112; h++) {} const r = { a: q }; delete r.b; return r.a === q && r.a.z === i"),
    ("that is thrown", "try { const q = { z: i }; for (let h = 0; h < 112; h++) {} throw { a: q, b: q }; } catch (e) { return e.a === e.b && e.a.z === i; }"),
    ("three deep", "const q = { z: i }; for (let h = 0; h < 112; h++) {} const r = { a: q }, s = { r, q }; delete s.b; return s.r === r && s.r.a === q && s.q.z === i"),
    ("the outer one first", "let s, r, q; for (let h = 0; h < 112; h++) {} q = { z: i }; r = { a: q }; s = { r }; delete s.b; return s.r === r && r.a === q && q.z === i"),
    ("that a closure has", "const q = { z: i }; let r = null; const get = () => r; for (let h = 0; h < 112; h++) {} r = { a: q }; delete r.b; return get() === r && get().a === q && q.z === i"),
    ("the inner one in the caller, the outer one in what it calls", "const q = { z: i }; const r = wrap(q, i === 397 ? '1' : i); return r.v === q && q.z === i"),
    ("the outer one in the caller, the inner one in what it calls", "const q = { z: i }, r = { a: q }; return trim(q, r, i === 397 ? '1' : i) && r.a === q && q.z === i"),
    ("two apart", "const q = { z: i }, p = { z: i }; for (let h = 0; h < 112; h++) {} const r = { a: q }; delete r.b; return r.a !== p && p.z === i"),
];

/// What a function that returns whether it is right gives.
const RIGHT: &str = "true true true true true true true true";

/// Has the functions of `i` whose bodies are in `cases`, with what is wanted for 0 to 3 and 396 to 399, called 400 times interpreted and compiled.
fn check<'c>(cases: impl Iterator<Item = (&'c str, &'c str, &'c str)> + Clone) {
    let platform = DefaultPlatform::default();
    let mut wrong = Vec::new();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(Jit::from(0))), ("compiled later", Some(Jit::from(50))), ("compiled meanwhile", Some(Jit::default()))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |jit| Executor::default().with_tier(jit));
            let js = set.spawn(executor, &Builtins);
            for (what, body, want) in cases.clone() {
                let text = format!(
                    "globalThis.got = (() => {{ let kept; const seen = f => f(); const wrap = (v, x) => {{ const s = {{ v }}; s.n = x * 2; return s; }}; const trim = (v, w, x) => {{ v.n = x * 2; return w.a === v; }}; const f = i => {{ {body}; }}; const got = []; for (let i = 0; i < 400; i++) {{ const v = JSON.stringify(f(i)); if (i < 4 || i > 395) got.push(v); }} return got.join(' '); }})()"
                );
                js.eval(&Source { text: &text, file: "paths.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    if &**got != want {
                        wrong.push(format!("{what}, {how}: {}, not {want}", &**got));
                    }
                });
            }
        });
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_object_keeps_what_it_got_on_the_path_taken() {
    check(PATHS.into_iter());
}

#[test]
fn objects_in_a_circle_are_made() {
    check(CIRCLES.into_iter().map(|(what, body)| (what, body, RIGHT)));
}

#[test]
fn one_object_stays_one_where_paths_meet() {
    check(SHARED.into_iter().map(|(what, body)| (what, body, RIGHT)));
}

#[test]
fn one_object_stays_one_around_a_loop() {
    check(ROUNDS.into_iter().map(|(what, body)| (what, body, RIGHT)));
}

#[test]
fn a_loop_leaves_what_it_changed_to_closures() {
    check(LEAVES.into_iter().map(|(what, body)| (what, body, RIGHT)));
}

#[test]
fn objects_in_objects_are_there_after_an_exit() {
    check(EXITS.into_iter().map(|(what, body)| (what, body, RIGHT)));
}
