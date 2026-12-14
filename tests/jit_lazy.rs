#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use j8builtins::Builtins;
use j8executor::{Entry, Executor, JitFunction, Tier as ExecutorTier, Tiered, WasmTier};
use j8framework::{Callback, CreateParams, Error, FuncId, Isolate, Scope, Source, Value};
use j8platform::DefaultPlatform;

#[derive(Clone, Copy)]
enum Tier {
    Interpreter,
    Immediate,
    Default,
}

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Immediate => "threshold 0",
            Self::Default => "default threshold",
        }
    }
}

struct Case {
    what: &'static str,
    text: &'static str,
    want: &'static str,
}

const CASES: &[Case] = &[
    Case {
        what: "a fresh closure on each call, its name still lazy when the read is cached",
        text: "function mk() { return function inner() {}; } function nm(f) { return f.name; } let s = 0; for (let i = 0; i < 5000; i++) s += nm(mk()).length; s",
        want: "25000",
    },
    Case { what: "the same read in a top-level loop", text: "let s = 0; for (let i = 0; i < 5000; i++) { const f = function inner() {}; s += f.name.length; } s", want: "25000" },
    Case {
        what: "one site sees a resolved name and a lazy one",
        text: "function nm(f) { return f.name; } const a = function first() {}; nm(a); let s = 0; for (let i = 0; i < 5000; i++) s += nm(i & 1 ? a : function second() {}).length; s",
        want: "27500",
    },
    Case {
        what: "a constructor's name through `constructor`",
        text: "function cn(x) { return x.constructor.name; } let s = 0; for (let i = 0; i < 5000; i++) { class K {} s += cn(new K()).length; } s",
        want: "5000",
    },
    Case {
        what: "the name lives on the prototype",
        text: "function nm(o) { return o.name; } let s = 0; for (let i = 0; i < 5000; i++) s += nm(Object.create(function inner() {})).length; s",
        want: "25000",
    },
    Case { what: "an ordinary object's own `name` is a plain value", text: "function nm(o) { return o.name; } let s = 0; for (let i = 0; i < 5000; i++) s += nm({ name: i }); s", want: "12497500" },
    Case { what: "an arrow function's inferred name", text: "let s = 0; for (let i = 0; i < 5000; i++) { const g = () => i; s += g.name.length; } s", want: "5000" },
];

const MIXED_SITE_SCRIPT: &str = "
var gA = 3;
var gB = 5;
function unusedHelper(z) { return z.missing + gA; }
function leaf1(k) { return k + gA; }
function leaf2(k) { return k * 2 + gB; }
function mix(obj, n) {
    obj.a = n + gA;
    obj.b = leaf1(obj.a) + leaf2(n);
    return obj.a + obj.b + gB;
}
let acc = 0;
const box = { a: 0, b: 0 };
for (let i = 0; i < 200; i++) acc += mix(box, i);
acc
";

fn completion(text: &str, tier: Tier) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = match tier {
        Tier::Interpreter => Executor::default(),
        Tier::Immediate => Executor::default().with_tier(j8jit::Jit::from(0)),
        Tier::Default => Executor::default().with_tier(j8jit::Jit::default()),
    };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "jit_lazy.js" }).unwrap_or_else(|e| panic!("script failed ({}): {e:?}\n{text}", tier.label()));
    isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).unwrap_or_else(|e| panic!("ToString failed ({}): {e:?}\n{text}", tier.label())))
    })
}

#[test]
fn lazy_name_matches_the_interpreter() {
    for case in CASES {
        for tier in [Tier::Interpreter, Tier::Immediate, Tier::Default] {
            assert_eq!(completion(case.text, tier), case.want, "{} ({}): {}", case.what, tier.label(), case.text);
        }
    }
}

struct SpyTier {
    inner: j8jit::Jit,
    executed_compiled: Arc<Mutex<BTreeSet<FuncId>>>,
}

impl SpyTier {
    fn new(inner: j8jit::Jit) -> (Self, Arc<Mutex<BTreeSet<FuncId>>>) {
        let log = Arc::new(Mutex::new(BTreeSet::new()));
        (Self { inner, executed_compiled: Arc::clone(&log) }, log)
    }

    fn record(&self, id: FuncId, r: &Tiered) {
        if matches!(r, Tiered::Resumed) {
            self.executed_compiled.lock().expect("lock").insert(id);
        }
    }
}

impl ExecutorTier for SpyTier {
    fn enter(&self, e: &mut Entry<'_, '_, '_, '_, '_>) -> Tiered {
        let id = e.function().id();
        let r = self.inner.enter(e);
        self.record(id, &r);
        r
    }

    fn osr(&self, e: &mut Entry<'_, '_, '_, '_, '_>, at: usize) -> Tiered {
        let id = e.function().id();
        let r = self.inner.osr(e, at);
        self.record(id, &r);
        r
    }

    fn resume(&self, e: &mut Entry<'_, '_, '_, '_, '_>, pc: usize) -> Tiered {
        let id = e.function().id();
        let r = self.inner.resume(e, pc);
        self.record(id, &r);
        r
    }

    fn eager(&self) -> bool {
        self.inner.eager()
    }

    fn call<'scope>(&self, exe: &Executor, a: &mut Scope<'scope, '_>, f: FuncId, callee: Value<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Option<Result<Value<'scope>, Error>> {
        let res = self.inner.call(exe, a, f, callee, this, args);
        if res.is_some() {
            self.executed_compiled.lock().expect("lock").insert(f);
        }
        res
    }

    fn callback<'scope>(&self, exe: &Executor, a: &mut Scope<'scope, '_>, f: JitFunction<'_>, callee: Value<'scope>, this: Value<'scope>) -> Option<Callback<'scope>> {
        self.inner.callback(exe, a, f, callee, this)
    }

    fn entered(&self) {
        self.inner.entered();
    }

    fn wasm(&self) -> Option<Arc<dyn WasmTier + Send + Sync>> {
        self.inner.wasm()
    }
}

#[test]
fn mixed_site_function_compiles_and_matches_interpreter() {
    for tier in [Tier::Interpreter, Tier::Immediate, Tier::Default] {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams::default());
        let (executor, compiled_log) = match tier {
            Tier::Interpreter => (Executor::default(), None),
            Tier::Immediate => {
                let (spy, log) = SpyTier::new(j8jit::Jit::from(0));
                (Executor::default().with_tier(spy), Some(log))
            }
            Tier::Default => {
                let (spy, log) = SpyTier::new(j8jit::Jit::default());
                (Executor::default().with_tier(spy), Some(log))
            }
        };
        let cx = isolate.create_context(&Builtins);
        let r = executor.eval(&mut isolate, &cx, &Source { text: MIXED_SITE_SCRIPT, file: "jit_mixed.js" }).expect("mixed site script runs");
        let mix_val = executor.eval(&mut isolate, &cx, &Source { text: "mix", file: "mix_fn.js" }).expect("mix fn");
        let unused_val = executor.eval(&mut isolate, &cx, &Source { text: "unusedHelper", file: "unused_fn.js" }).expect("unused fn");
        isolate.enter(&cx, &executor, |a| {
            let v = a.local(&r);
            assert_eq!(&**a.to_string(v).expect("ToString"), "83400", "{}", tier.label());

            let mix_fn = a.local(&mix_val).as_object().and_then(|o| o.closure()).expect("mix closure");
            let unused_fn = a.local(&unused_val).as_object().and_then(|o| o.closure()).expect("unused closure");
            let mix_jit = executor.jit_closure_function(&mix_fn);
            let unused_jit = executor.jit_closure_function(&unused_fn);
            assert!(mix_jit.is_prepared(), "executed function must initialize ExecutionData");
            match (&tier, compiled_log) {
                (Tier::Interpreter, None) => assert_eq!(mix_jit.tier_word().get(), 0),
                (Tier::Immediate | Tier::Default, Some(log)) => {
                    assert_ne!(mix_jit.tier_word().get(), 0, "expected `mix` to compile under {}", tier.label());
                    assert!(log.lock().expect("lock").contains(&mix_jit.id()), "expected `mix` to execute compiled JIT code under {}", tier.label());
                    assert!(!log.lock().expect("lock").contains(&unused_jit.id()));
                }
                _ => unreachable!(),
            }
            assert_eq!(unused_jit.tier_word().get(), 0);
            assert!(!unused_jit.is_prepared(), "uncalled function must keep ExecutionData unallocated");
            assert!(unused_jit.property(0).is_none());
            assert!(unused_jit.global(0).is_none());
        });
    }
}
