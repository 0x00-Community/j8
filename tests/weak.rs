// WeakRef, FinalizationRegistry, WeakMap and WeakSet against real collections. test262 cannot check this: whether and when
// something is collected is up to the host. Here the host collects: isolate.collect() between scripts, and gc() inside a
// script (a full collection at the script's next safepoint, with the script's frames on the stack).
use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{ContextBrand, CreateParams, Error, Isolate, Scope, ScopeGlobal, Source, Value};
use j8platform::DefaultPlatform;

#[expect(clippy::unnecessary_wraps, reason = "a native function's signature")]
fn gc<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    a.stop.request_full_collect();
    Ok(Value::Undefined)
}

#[expect(clippy::unnecessary_wraps, reason = "a native function's signature")]
#[expect(clippy::cast_precision_loss, reason = "a collection count is far below 2^53")]
fn generation<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
    Ok(Value::Number(a.mc.generation() as f64))
}

struct Js<'i, 'p> {
    isolate: &'i mut Isolate<'p>,
    executor: Executor<'p>,
    cx: ScopeGlobal<'p, ContextBrand>,
}

impl Js<'_, '_> {
    fn eval<R>(&mut self, text: &str, f: impl for<'s> FnOnce(Value<'s>) -> R) -> R {
        let g = self.executor.eval(self.isolate, &self.cx, &Source { text, file: "weak.js" }).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        self.isolate.enter(&self.cx, &self.executor, |a| f(a.local(&g)))
    }

    fn run(&mut self, text: &str) {
        self.eval(text, |_| ());
    }

    fn truth(&mut self, text: &str) -> bool {
        self.eval(text, |v| v == Value::Bool(true))
    }

    #[expect(clippy::redundant_closure_for_method_calls, reason = "the closure is generic over the scope lifetime; the method path is not")]
    fn number(&mut self, text: &str) -> f64 {
        self.eval(text, |v| v.as_number()).unwrap_or_else(|| panic!("{text}: not a number"))
    }

    fn collect(&mut self) {
        self.isolate.collect();
    }
}

// threshold: collect after every so many bytes allocated (many young collections, objects moved by each)
fn with_js(jit: bool, threshold: Option<usize>, f: impl FnOnce(&mut Js<'_, '_>)) {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams { collect_threshold: threshold.and_then(NonZeroUsize::new), ..CreateParams::default() });
    let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
    let cx = isolate.create_context(&Builtins);
    isolate
        .enter(&cx, &executor, |a| {
            for (name, native) in [("gc", gc as j8framework::NativeFn), ("generation", generation)] {
                let function = a.context.native(a.mc, native);
                a.set_named(a.context.global.into(), name, function.into())?;
            }
            Ok::<_, Error>(())
        })
        .expect("natives installed");
    f(&mut Js { isolate: &mut isolate, executor, cx });
}

const MODES: [(bool, Option<usize>); 4] = [(false, None), (true, None), (false, Some(16 << 10)), (true, Some(16 << 10))];

#[test]
fn a_target_only_weak_refs_point_at_is_collected() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run("globalThis.held = {}; globalThis.refs = [new WeakRef({}), new WeakRef(Symbol('s')), new WeakRef(held)];");
            js.collect();
            assert!(js.truth("refs[0].deref() === undefined && refs[1].deref() === undefined"), "jit {jit} threshold {threshold:?}");
            assert!(js.truth("refs[2].deref() === held"), "a target held elsewhere stays: jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn a_target_dereferenced_during_a_job_is_kept_until_the_job_ends() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            let kept = "const r = new WeakRef({}); const before = generation(); gc(); for (let i = 0; i < 10000; i++) {} \
                globalThis.r = r; generation() > before && r.deref() !== undefined";
            assert!(js.truth(kept), "collected inside the job, the target stays: jit {jit} threshold {threshold:?}");
            js.collect();
            assert!(js.truth("r.deref() === undefined"), "after the job: jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn the_cleanup_runs_once_for_each_dead_target_even_when_the_target_is_its_own_token() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run(
                "globalThis.calls = []; globalThis.fr = new FinalizationRegistry(h => calls.push(h)); globalThis.alive = {}; \
                 for (let i = 0; i < 100; i++) { const o = {}; fr.register(o, i, o); } fr.register(alive, 'alive', alive);",
            );
            js.collect();
            js.run("0");
            assert_eq!(js.number("calls.length"), 100.0, "jit {jit} threshold {threshold:?}");
            assert!(js.truth("calls.slice().sort((a, b) => a - b).every((h, i) => h === i)"), "each held value once: jit {jit} threshold {threshold:?}");
            js.collect();
            js.run("0");
            assert_eq!(js.number("calls.length"), 100.0, "no second call, nothing for a live target: jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn an_unregistered_cell_gets_no_cleanup() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            assert!(js.truth(
                "globalThis.calls = []; globalThis.fr = new FinalizationRegistry(h => calls.push(h)); globalThis.token = {}; \
                 (function () { fr.register({}, 'gone', token); fr.register({}, 'stays'); })(); fr.unregister(token)"
            ));
            js.collect();
            js.run("0");
            assert!(js.truth("calls.length === 1 && calls[0] === 'stays'"), "jit {jit} threshold {threshold:?}");
            assert!(js.truth("fr.unregister(token) === false"), "jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn a_dead_token_does_not_keep_its_cell_and_a_dead_registry_does_not_run() {
    with_js(false, None, |js| {
        js.run(
            "globalThis.calls = []; globalThis.target = {}; globalThis.fr = new FinalizationRegistry(h => calls.push(h)); \
             (function () { fr.register(target, 'kept', {}); const lost = new FinalizationRegistry(h => calls.push('lost')); lost.register({}, 1); })();",
        );
        js.collect();
        js.run("0");
        assert!(js.truth("calls.length === 0"), "the token died, the target did not; the other registry is gone");
        js.run("target = null;");
        js.collect();
        js.run("0");
        assert!(js.truth("calls.length === 1 && calls[0] === 'kept'"));
    });
}

/// How much a script does. With a threshold below what a collection takes itself, nearly every call of a native collects: a
/// tenth is still ten thousand collections, and all of it takes minutes in a debug build.
fn rounds(threshold: Option<usize>, n: usize) -> usize {
    if threshold.is_some() { n / 10 } else { n }
}

fn keys(threshold: Option<usize>) -> String {
    let n = rounds(threshold, 2000);
    format!(
        "globalThis.keys = []; globalThis.wm = new WeakMap(); globalThis.ws = new WeakSet(); globalThis.values = []; \
         for (let i = 0; i < {n}; i++) {{ const k = i % 2 ? {{}} : Symbol(); keys.push(k); wm.set(k, i); ws.add(k); }} \
         (function () {{ for (let i = 0; i < {n}; i++) {{ const v = {{}}; values.push(new WeakRef(v)); wm.set({{}}, v); ws.add({{}}); }} }})();"
    )
}

const FOUND: &str = "keys.every((k, i) => wm.get(k) === i && wm.has(k) && ws.has(k))";

fn garbage(threshold: Option<usize>) -> String {
    let n = rounds(threshold, 20000);
    format!("(function () {{ let n = 0; for (let i = 0; i < {n}; i++) n += new Array(16).fill(i).length; gc(); for (let i = 0; i < 10000; i++) n++; return n; }})()")
}

#[test]
fn weak_collections_find_their_keys_after_collections_move_them() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            let before = js.number("generation()");
            js.run(&keys(threshold));
            js.run(&garbage(threshold));
            assert!(js.number("generation()") > before, "collections ran inside the scripts: jit {jit} threshold {threshold:?}");
            assert!(js.truth(FOUND), "jit {jit} threshold {threshold:?}");
            assert!(js.truth(&format!("const g = generation(); {}; generation() > g && {FOUND}", garbage(threshold))), "a collection in the same script: jit {jit} threshold {threshold:?}");
            js.collect();
            assert!(js.truth(FOUND), "after a full collection: jit {jit} threshold {threshold:?}");
            assert!(js.truth("keys.every(k => wm.delete(k) && !wm.has(k) && ws.delete(k) && !ws.has(k))"), "jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn a_weak_map_lets_go_of_the_value_of_a_dead_key() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run(&keys(threshold));
            js.collect();
            assert!(js.truth(FOUND), "the live keys stay: jit {jit} threshold {threshold:?}");
            js.collect();
            assert!(js.truth("values.every(r => r.deref() === undefined)"), "values of dead keys die: jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn an_entry_whose_value_reaches_its_key_goes_with_the_key() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run(
                "globalThis.wm = new WeakMap(); globalThis.held = {}; globalThis.refs = {}; \
                 { const own = {}; wm.set(own, { own }); refs.own = new WeakRef(own); } \
                 { const s = Symbol('s'); wm.set(s, () => s); refs.symbol = new WeakRef(s); } \
                 { const a = {}, b = {}; wm.set(a, { b }); wm.set(b, { a }); refs.a = new WeakRef(a); refs.b = new WeakRef(b); } \
                 { const other = new WeakMap(), a = {}, b = {}; wm.set(a, { b, other }); other.set(b, { a }); refs.across = new WeakRef(a); refs.other = new WeakRef(other); } \
                 wm.set(held, { held, big: [1, 2, 3] });",
            );
            js.collect();
            let left = js.eval("Object.entries(refs).filter(([, r]) => r.deref() !== undefined).map(([k]) => k).join()", |v| format!("{v:?}"));
            assert!(js.truth("Object.values(refs).every((r) => r.deref() === undefined)"), "left: {left}, jit {jit} threshold {threshold:?}");
            assert!(js.truth("wm.get(held).held === held && wm.get(held).big.length === 3"), "a key held elsewhere keeps its value: jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn a_dead_key_lets_its_value_go_in_the_same_collection() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run("globalThis.wm = new WeakMap(); { const v = {}; wm.set({}, v); globalThis.value = new WeakRef(v); }");
            js.collect();
            assert!(js.truth("value.deref() === undefined"), "jit {jit} threshold {threshold:?}");
        });
    }
}

#[test]
fn a_value_reached_through_a_chain_of_entries_stays() {
    for (jit, threshold) in MODES {
        with_js(jit, threshold, |js| {
            js.run(
                "globalThis.maps = [new WeakMap(), new WeakMap(), new WeakMap()]; globalThis.first = {}; \
                 { const keys = [first]; for (let i = 1; i < 300; i++) keys.push({ i }); \
                   for (let i = 299; i > 0; i--) maps[i % 3].set(keys[i - 1], { next: keys[i], text: 'v' + i }); }",
            );
            js.collect();
            js.run("globalThis.filler = []; for (let i = 0; i < 20000; i++) filler.push({ i }); filler = null;");
            js.collect();
            assert!(
                js.truth("(() => { let k = first; for (let i = 1; i < 300; i++) { const v = maps[i % 3].get(k); if (v?.text !== 'v' + i || v.next.i !== i) return i; k = v.next } return true })()"),
                "jit {jit} threshold {threshold:?}"
            );
            js.run("first = null");
            js.run("globalThis.last = new WeakRef(maps[2]); maps = null");
            js.collect();
            assert!(js.truth("last.deref() === undefined"), "a table that dies with its entries: jit {jit} threshold {threshold:?}");
        });
    }
}
