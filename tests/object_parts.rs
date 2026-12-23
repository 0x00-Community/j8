//! What only few objects have is beside them, in parts that are made when they are needed. Whatever comes first, nothing that was there may be lost, with
//! collections in between and without.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

/// Kinds of objects, each with what must stay true of it.
const KINDS: &str = "({
    plain: () => { const o = { own: 1 }; return [o, () => o.own === 1] },
    array: () => { const o = [1, 2, 3]; return [o, () => o[0] === 1 && o[2] === 3 && Array.isArray(o)] },
    arrow: () => { const k = {}; const o = x => [k, x]; return [o, () => o(5)[0] === k && o(5)[1] === 5 && typeof o === 'function'] },
    method: () => { const o = function () { return this }; return [o, () => o.call(k) === k && new o() instanceof o] },
    class: () => { class A { #p = 4; get p() { return this.#p } } return [A, () => new A().p === 4] },
    native: () => { const o = Math.max.bind(null, 7); return [o, () => o(3) === 7 && o(9) === 9] },
    builtin: () => { const o = new Proxy(Array.prototype.at, {}).constructor === Function && Object.getOwnPropertyDescriptor(Map.prototype, 'size').get; return [o, () => o.call(new Map([[1, 2]])) === 1] },
    map: () => { const o = new Map([[k, 1]]); return [o, () => o.get(k) === 1 && o.size === 1] },
    promise: () => { const o = Promise.resolve(3); return [o, () => Object.prototype.toString.call(o) === '[object Promise]' && o.then !== undefined] },
    date: () => { const o = new Date(77); return [o, () => o.getTime() === 77] },
    regexp: () => { const o = /a(b)/g; return [o, () => { o.lastIndex = 0; return o.exec('ab')[1] === 'b' }] },
    error: () => { const o = new Error('m'); return [o, () => o.message === 'm' && o instanceof Error] },
    text: () => { const o = new String('xyz'); return [o, () => o[1] === 'y' && o.length === 3] },
    typed: () => { const o = new Uint8Array([4, 5]); return [o, () => o[1] === 5 && o.length === 2] },
    arguments: () => { const o = (function (a) { return arguments })(6); return [o, () => o[0] === 6 && o.length === 1] },
})";

/// What is done to an object, each with what must be true of it from then on.
const STEPS: &str = "({
    symbol: o => { const s = Symbol(), v = {}; o[s] = v; return () => o[s] === v && Object.getOwnPropertySymbols(o).includes(s) },
    dictionary: o => { o.gone = 1; o.kept = k; delete o.gone; return () => o.kept === k && !('gone' in o) },
    many: o => { for (let i = 0; i < 40; i++) o['p' + i] = i; return () => o.p0 === 0 && o.p39 === 39 && Object.keys(o).includes('p7') },
    prototype: o => { const c = Object.create(o); c.x = 8; return () => c.x === 8 && Object.getPrototypeOf(c) === o && !Object.hasOwn(o, 'x') && Object.create(o).x === undefined },
    sparse: o => { if (!Array.isArray(o)) return () => true; o[90000] = k; return () => o[90000] === k && o.length === 90001 && !(80000 in o) },
})";

fn check(jit: bool) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    let mut texts = vec![format!(
        "var k = {{}}, kinds = {KINDS}, steps = {STEPS}, orders = [[]];
         for (const _ in steps) orders = orders.flatMap(o => Object.keys(steps).filter(s => !o.includes(s)).map(s => [...o, s]));
         var all = Object.keys(kinds).flatMap(kind => orders.map(order => {{ const [o, right] = kinds[kind](); return {{ name: kind + ': ' + order, o, order, right: [right] }} }}));
         if (all.length !== 15 * 120) throw all.length;
         function step(i) {{ for (const a of all) a.right.push(steps[a.order[i]](a.o)) }}
         function look() {{ for (const a of all) a.right.forEach((r, i) => {{ if (!r()) throw a.name + ' lost ' + (i ? a.order[i - 1] : 'itself') }}) }}
         look()"
    )];
    texts.extend((0..5).map(|i| format!("step({i}); look()")));
    for (i, text) in texts.iter().enumerate() {
        // The first two steps are taken without a collection in between
        let again = if i == 1 { &[text.as_str()][..] } else { &[text.as_str(), "look()"] };
        for text in again {
            if let Err(e) = executor.eval(&mut isolate, &cx, &Source { text, file: "parts.js" }) {
                panic!("jit {jit}: {text}: {e:?}");
            }
            if i != 1 {
                isolate.collect();
            }
        }
    }
}

#[test]
fn parts_come_in_any_order_interpreted() {
    check(false);
}

#[test]
fn parts_come_in_any_order_compiled() {
    check(true);
}
