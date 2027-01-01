use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::rc::Rc;
use core::cell::RefCell;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;
use jellygas::{Graph, Op};

use super::{Js, JsNode};
use crate::js::Jit;

/// The guards that look at memory and left a loop, in the graphs of what runs when `f` is called with `{x, p: {x, y}}` and another object.
fn outside(f: &str) -> BTreeSet<&'static str> {
    let seen = Rc::new(RefCell::new(BTreeSet::new()));
    let mut jit = Jit::from(50);
    jit.drawn = Some(Box::new({
        let seen = Rc::clone(&seen);
        move |g: &mut Graph<Js>| {
            g.optimize();
            seen.borrow_mut().extend(g.hoisted().iter().filter_map(|&(v, _)| match &g.inst(v).op {
                Op::Language(JsNode::CheckShape(..)) => Some("shape"),
                Op::Language(JsNode::CheckFunc(..)) => Some("function"),
                Op::Language(JsNode::Global(..)) => Some("global"),
                _ => None,
            }));
        }
    }));
    let text = alloc::format!(
        "var G = {{ x: 1 }}, H = 1; let L = {{ x: 1 }};
         function made() {{ return {{ x: 1, p: {{ x: 2, y: 3 }} }}; }}
         {f}
         let sum = 0; for (let r = 0; r < 20; r++) sum += f(made(), {{ y: 1 }}, 300); if (!(sum > 0)) throw sum;"
    );
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = Executor::default().with_tier(jit);
    let context = isolate.create_context(&Builtins);
    executor.eval(&mut isolate, &context, &Source { text: &text, file: "memory.js" }).unwrap_or_else(|e| panic!("{f}: {e:?}"));
    drop(executor);
    seen.take()
}

#[test]
fn a_guard_leaves_the_loop_when_only_other_memory_is_written() {
    for (what, f, guards) in [
        ("nothing is written", "function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) s += o.p.x; return s; }", &["shape"][..]),
        ("a property is written, a shape looked at", "function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) { q.y = i; s += o.x; } return s; }", &["shape"]),
        ("a variable is written, a shape looked at", "function f(o, q, n) { let s = 0, k = 0; const g = () => { k++; }; for (let i = 0; i < n; i++) { g(); s += o.x; } return s + k; }", &["shape"]),
        (
            "a variable is written, what a property has looked at",
            "function f(o, q, n) { let s = 0, k = 0; const g = () => { k++; }; o.m = function () { return 1; }; for (let i = 0; i < n; i++) { g(); s += o.m(); } return s + k; }",
            &["shape", "function"],
        ),
        ("a property is written, a global looked at", "function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) { q.y = i; s += G.x; } return s; }", &["shape", "global"]),
    ] {
        let got = outside(f);
        assert!(guards.iter().all(|g| got.contains(g)), "{what}: {guards:?} are to leave the loop, and {got:?} do");
    }
}

#[test]
fn a_guard_stays_in_the_loop_when_its_memory_is_written_or_a_script_may_run() {
    for (what, f, guards) in [
        ("a script may run", "function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) { q[i & 1 ? 'y' : 'z'] = i; s += o.x; } return s; }", &["shape", "global"][..]),
        (
            "a function that is not gone into is called",
            "function h(n) { return arguments.length + n; } function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) { h(i); s += o.x + G.x; } return s; }",
            &["shape", "global"],
        ),
        ("a global is stored, a global looked at", "function f(o, q, n) { let s = 0; for (let i = 0; i < n; i++) { H = i; s += G.x; } return s; }", &["global"]),
    ] {
        let got = outside(f);
        assert!(guards.iter().all(|g| !got.contains(g)), "{what}: {guards:?} are to stay in the loop, and {got:?} leave it");
    }
    // The shape of `q` may leave; that of what is read from the property that is written may not
    let f =
        "function f(o, q, n) { let s = 0; const a = [{ m() { return 1; } }, { m() { return 2; } }]; q = { y: a[0] }; for (let i = 0; i < n; i++) { q.y = a[i & 1]; s += q.y.m() + o.x; } return s; }";
    assert!(!outside(f).contains("function"), "a function found through the property that is written");
}
