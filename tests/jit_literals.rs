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
