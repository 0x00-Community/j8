//! Parentheses around an expression do not change the reference it evaluates to (ECMA-262, the grouping operator):
//! `typeof (x)`, `delete (o.p)`, `(o.m)()` and `(o.m)\`t\`` act as their bare forms. The exceptions are the spec's
//! own: a comma, logical or assignment expression is a value, and a parenthesized identifier is no `IdentifierRef`, so
//! `(f) = function () {}` leaves the function unnamed. Every case runs in the interpreter and, where there is one, in the
//! JIT; the expected values are what Bun 1.4 and Node 26 print for the same scripts.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Error, Isolate, Source};
use j8platform::DefaultPlatform;

struct Case {
    what: &'static str,
    text: &'static str,
    want: &'static str,
}

/// `typeof` and `delete` look through parentheses.
const TYPEOF_AND_DELETE: &[Case] = &[
    Case { what: "typeof (undeclared)", text: "typeof (notDeclared)", want: "undefined" },
    Case { what: "typeof ((undeclared))", text: "typeof ((notDeclared))", want: "undefined" },
    Case { what: "typeof (undeclared) in a function", text: "(function () { return typeof (notDeclared); })()", want: "undefined" },
    Case { what: "typeof (undeclared) in strict code", text: "(function () { 'use strict'; return typeof (notDeclared); })()", want: "undefined" },
    Case { what: "typeof (undeclared) under with", text: "(function () { with ({}) { return typeof (notDeclared); } })()", want: "undefined" },
    Case { what: "typeof (global)", text: "typeof (Math)", want: "object" },
    Case { what: "TiddlyWiki's boot check", text: "(function () { if (typeof(exports) === 'undefined') { return 'boots'; } return 'no'; })()", want: "boots" },
    Case { what: "typeof (undeclared, 1) reads the name", text: "(function () { try { return typeof (notDeclared, 1); } catch (e) { return e.name; } })()", want: "ReferenceError" },
    Case { what: "typeof (x) in x's dead zone", text: "(function () { try { typeof (late); let late; return 'no'; } catch (e) { return e.name; } })()", want: "ReferenceError" },
    Case { what: "delete (o.p)", text: "(function () { var o = { p: 1 }; return [delete (o.p), 'p' in o].join(); })()", want: "true,false" },
    Case { what: "delete ((o['p']))", text: "(function () { var o = { p: 1 }; return [delete ((o['p'])), 'p' in o].join(); })()", want: "true,false" },
];

/// A tag is called with the this value of its reference, as a callee is.
const TAGS: &[Case] = &[
    Case { what: "this.#m`t`", text: "(function () { class C { #m() { return this; } t() { return this.#m`t` === this; } } return new C().t(); })()", want: "true" },
    Case { what: "super.m`t`", text: "(function () { class A { m() { return this; } } class B extends A { t() { return super.m`t` === this; } } return new B().t(); })()", want: "true" },
    Case { what: "m`t` inside with (o)", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; with (o) { return m`t`; } })()", want: "true" },
];

/// A parenthesized callee or tag keeps its reference; a comma, logical or assignment expression is a value.
const PARENTHESIZED_CALLEES: &[Case] = &[
    Case { what: "(o.m)()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o.m)(); })()", want: "true" },
    Case { what: "((o.m))()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return ((o.m))(); })()", want: "true" },
    Case { what: "(o['m'])()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o['m'])(); })()", want: "true" },
    Case { what: "(o.m)(...args)", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; var a = []; return (o.m)(...a); })()", want: "true" },
    Case { what: "(o.m)(...args, 1)", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; var a = []; return (o.m)(...a, 1); })()", want: "true" },
    Case { what: "(o.m)?.()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o.m)?.(); })()", want: "true" },
    Case { what: "(o?.m)()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.m)(); })()", want: "true" },
    Case { what: "(o?.m)?.()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.m)?.(); })()", want: "true" },
    Case { what: "(o?.p.m)()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.p.m)(); })()", want: "true" },
    Case { what: "(o?.['m'])()", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.['m'])(); })()", want: "true" },
    Case { what: "(n?.m)() with n null", text: "(function () { var n = null; try { (n?.m)(); return 'no'; } catch (e) { return e.name; } })()", want: "TypeError" },
    Case { what: "(n?.m)?.() with n null", text: "(function () { var n = null; return String((n?.m)?.()); })()", want: "undefined" },
    Case { what: "(this.#m)()", text: "(function () { class C { #m() { return this; } t() { return (this.#m)() === this; } } return new C().t(); })()", want: "true" },
    Case { what: "(o?.#m)()", text: "(function () { class C { #m() { return this; } t() { var o = this; return (o?.#m)() === this; } } return new C().t(); })()", want: "true" },
    Case { what: "(super.m)()", text: "(function () { class A { m() { return this; } } class B extends A { t() { return (super.m)() === this; } } return new B().t(); })()", want: "true" },
    Case { what: "(super['m'])()", text: "(function () { class A { m() { return this; } } class B extends A { t() { return (super['m'])() === this; } } return new B().t(); })()", want: "true" },
    Case { what: "(m)() inside with (o)", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; with (o) { return (m)(); } })()", want: "true" },
    Case { what: "(eval)(src) is a direct eval", text: "(function () { var local = 'inner'; return (eval)('local'); })()", want: "inner" },
    Case { what: "((eval))(src) is a direct eval", text: "(function () { var local = 'inner'; return ((eval))('local'); })()", want: "inner" },
    Case { what: "(0, eval)(src) is an indirect eval", text: "(function () { var localOnly = 1; return (0, eval)('typeof localOnly'); })()", want: "undefined" },
    Case { what: "(0, o.m)() loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((0, o.m)()); })()", want: "undefined" },
    Case { what: "(o.m, o.m)() loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((o.m, o.m)()); })()", want: "undefined" },
    Case { what: "(o.m || 0)() loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((o.m || 0)()); })()", want: "undefined" },
    Case { what: "(o.m = o.m)() loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((o.m = o.m)()); })()", want: "undefined" },
    Case { what: "(o?.m ?? 0)() loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((o?.m ?? 0)()); })()", want: "undefined" },
    Case { what: "(o.m)`t`", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o.m)`t`; })()", want: "true" },
    Case { what: "((o['m']))`t`", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return ((o['m']))`t`; })()", want: "true" },
    Case { what: "(o?.m)`t`", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.m)`t`; })()", want: "true" },
    Case { what: "(o?.p.m)`t`", text: "(function () { var o = { m() { return this === o; }, p: { m() { return this === o.p; } } }; return (o?.p.m)`t`; })()", want: "true" },
    Case { what: "(this.#m)`t`", text: "(function () { class C { #m() { return this; } t() { return (this.#m)`t` === this; } } return new C().t(); })()", want: "true" },
    Case { what: "(super.m)`t`", text: "(function () { class A { m() { return this; } } class B extends A { t() { return (super.m)`t` === this; } } return new B().t(); })()", want: "true" },
    Case { what: "(0, o.m)`t` loses this", text: "(function () { 'use strict'; var o = { m() { return this; } }; return String((0, o.m)`t`); })()", want: "undefined" },
];

#[derive(Clone, Copy, Debug)]
enum Tier {
    Interpreter,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Jit,
}

const TIERS: &[Tier] = &[
    Tier::Interpreter,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    Tier::Jit,
];

fn completion(tier: Tier, text: &str) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = match tier {
        Tier::Interpreter => Executor::default(),
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        Tier::Jit => Executor::default().with_tier(j8jit::Jit::from(0)),
    };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "references.js" });
    isolate.enter(&cx, &executor, |a| match r {
        Ok(g) => {
            let v = a.local(&g);
            String::from(&**a.to_string(v).expect("ToString"))
        }
        Err(Error::Exception) => {
            let v = a.take_exception();
            format!("Uncaught {}", String::from(&**a.to_string(v).expect("ToString")))
        }
        Err(e) => format!("not run: {e}"),
    })
}

fn check(cases: &[Case]) {
    let mut bad = Vec::new();
    for &tier in TIERS {
        for case in cases {
            let got = completion(tier, case.text);
            if got != case.want {
                bad.push(format!("{} ({tier:?})\n  script: {}\n  want: {}\n  got:  {got}", case.what, case.text, case.want));
            }
        }
    }
    assert!(bad.is_empty(), "{} of {} cases differ:\n{}", bad.len(), cases.len() * TIERS.len(), bad.join("\n"));
}

#[test]
fn typeof_and_delete_see_through_parentheses() {
    check(TYPEOF_AND_DELETE);
}

#[test]
fn a_tag_keeps_this() {
    check(TAGS);
}

#[test]
fn a_parenthesized_callee_keeps_this() {
    check(PARENTHESIZED_CALLEES);
}
