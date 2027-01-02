use j8::{Bytes, Function};
use j8executor::Executor;
use j8framework::{Error, Scope, Value};
use j8platform::DefaultPlatform;

#[derive(j8::Trace)]
struct Animal {
    name: String,
}

#[j8::class]
impl Animal {
    #[js(constructor)]
    fn new(name: String) -> Self {
        Self { name }
    }

    fn describe(&self) -> String {
        format!("{} the animal", self.name)
    }

    fn rename(&mut self, name: String) {
        self.name = name;
    }
}

#[derive(j8::Trace)]
struct Dog {
    base: Animal,
    tricks: u32,
}

impl AsRef<Animal> for Dog {
    fn as_ref(&self) -> &Animal {
        &self.base
    }
}

impl AsMut<Animal> for Dog {
    fn as_mut(&mut self) -> &mut Animal {
        &mut self.base
    }
}

#[j8::class(extends = Animal)]
impl Dog {
    #[js(constructor)]
    fn new(name: String) -> Self {
        Self { base: Animal { name }, tricks: 0 }
    }

    fn learn(&mut self) -> u32 {
        self.tricks += 1;
        self.tricks
    }
}

#[derive(Default, j8::Trace)]
struct Hooks<'scope> {
    on: Option<Function<'scope>>,
    kept: Option<Value<'scope>>,
}

#[j8::class]
impl<'scope> Hooks<'scope> {
    #[js(constructor)]
    fn new() -> Self {
        Self::default()
    }

    fn set(&mut self, f: Function<'scope>, keep: Value<'scope>) {
        self.on = Some(f);
        self.kept = Some(keep);
    }

    fn fire(&self, a: &mut Scope<'scope, '_>, x: f64) -> Result<Value<'scope>, Error> {
        let kept = self.kept.unwrap_or(Value::Undefined);
        match self.on {
            Some(f) => f.call(a, Value::Undefined, &[x.into(), kept]),
            None => Ok(Value::Undefined),
        }
    }
}

struct Bin;

#[j8::object("bin")]
impl Bin {
    fn reverse(b: Bytes) -> Bytes {
        Bytes(b.0.into_iter().rev().collect())
    }
}

j8::runtime! {
    Zoo {
        globals: [Animal, Dog, Hooks, Bin],
    }
}

#[test]
fn extends_functions_bytes_persistent() {
    let platform = Zoo::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Zoo::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const d = new Dog('rex');
            d.rename('max');
            const inherit = [d instanceof Dog, d instanceof Animal, Object.getPrototypeOf(Dog) === Animal, d.describe(), d.learn(), d.learn()].join();
            let wrong;
            try { Dog.prototype.learn.call(new Animal('cat')); } catch (e) { wrong = e instanceof TypeError; }
            const h = new Hooks();
            h.set((x, k) => x * 2 + k.n, { n: 1 });
            const bytes = Array.from(bin.reverse(new Uint8Array([1, 2, 3]).buffer)).join();
            [inherit, wrong, h.fire(20), bytes].join('|');
        ";
        let r = rt.eval(src, "t.js").expect("runs");
        assert_eq!(rt.text(&r), "true,true,true,max the animal,1,2|true|41|3,2,1");
    });
}

struct Sleep {
    started: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ms: u64,
}

impl std::future::Future for Sleep {
    type Output = ();

    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        match &self.started {
            Some(done) if done.load(std::sync::atomic::Ordering::Acquire) => std::task::Poll::Ready(()),
            Some(_) => std::task::Poll::Pending,
            None => {
                let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (flag, waker, ms) = (done.clone(), cx.waker().clone(), self.ms);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    flag.store(true, std::sync::atomic::Ordering::Release);
                    waker.wake();
                });
                self.started = Some(done);
                std::task::Poll::Pending
            }
        }
    }
}

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl, reason = "an async binding that is ready at once is part of what is tested")]
    async fn double(x: f64) -> f64 {
        x * 2.0
    }

    async fn after(ms: f64, text: String) -> String {
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small test delay")]
        Sleep { started: None, ms: ms as u64 }.await;
        format!("{text} after {ms}ms")
    }
}

j8::runtime! {
    Loop {
        globals: [Later],
    }
}

#[test]
fn async_bindings_settle_on_the_event_loop() {
    let platform = Loop::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Loop::runtime(set, Executor::default()).expect("runtime");
        rt.eval("globalThis.log = []; later.after(20, 'b').then(v => log.push(v)); later.double(21).then(v => log.push(v)); log.push(later.double(1) instanceof Promise);", "t.js").expect("runs");
        rt.run_until_idle().expect("settles");
        let r = rt.eval("log.join()", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "true,42,b after 20ms");
    });
    let plain = DefaultPlatform::default();
    j8::EventLoopSet::scope(&plain, std::num::NonZeroUsize::MIN, |set| {
        let rt = j8::Runtime::on::<Loop>(set, Executor::default()).expect("runtime");
        rt.eval("globalThis.got = 0; later.double(4).then(v => got = v);", "t.js").expect("runs");
        rt.run_until_idle().expect("settles");
        let r = rt.eval("got", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "8");
        let mut isolate = j8framework::Isolate::new(&plain, j8framework::CreateParams::default());
        let executor = Executor::default();
        let cx = isolate.create_context(&j8builtins::Builtins);
        isolate.enter(&cx, &executor, |a| {
            <Loop as j8::Host>::install(a);
        });
        let src = j8framework::Source { text: "try { later.double(1); 'no' } catch (e) { e instanceof TypeError }", file: "t.js" };
        let r = executor.eval(&mut isolate, &cx, &src).expect("runs");
        let text = isolate.enter(&cx, &executor, |a| {
            let v = a.local(&r);
            a.to_string(v).map(|s| String::from(&**s)).expect("ToString")
        });
        assert_eq!(text, "true");
    });
}

fn eval_text<'p>(isolate: &mut j8framework::Isolate<'p>, executor: &Executor<'p>, cx: &j8framework::ScopeGlobal<'p, j8framework::ContextBrand>, text: &str) -> String {
    let r = executor.eval(isolate, cx, &j8framework::Source { text, file: "t.js" }).expect("runs");
    isolate.enter(cx, executor, |a| {
        let v = a.local(&r);
        a.to_string(v).map(|s| String::from(&**s)).expect("ToString")
    })
}

#[test]
fn host_fields_keep_their_objects_across_collections() {
    let platform = DefaultPlatform::default();
    let mut isolate = j8framework::Isolate::new(&platform, j8framework::CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&j8builtins::Builtins);
    isolate.enter(&cx, &executor, |a| {
        <Zoo as j8::Host>::install(a);
    });
    eval_text(&mut isolate, &executor, &cx, "globalThis.h = new Hooks(); h.set((x, k) => x * 2 + k.n, { n: 1 }); 0");
    for _ in 0..3 {
        eval_text(&mut isolate, &executor, &cx, "for (let i = 0; i < 10000; i++) ({ i }); 0");
        isolate.collect();
    }
    assert_eq!(eval_text(&mut isolate, &executor, &cx, "h.fire(20)"), "41");
}

#[cfg(feature = "json")]
mod json {
    use j8::Json;
    use j8executor::Executor;
    use j8platform::DefaultPlatform;

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Point {
        x: f64,
        y: f64,
        tags: Vec<String>,
    }

    struct Geo;

    #[j8::object("geo")]
    impl Geo {
        fn mirror(p: Json<Point>) -> Json<Point> {
            let Point { x, y, mut tags } = p.0;
            tags.push(String::from("mirrored"));
            Json(Point { x: -x, y: -y, tags })
        }
    }

    j8::runtime! {
        Maps {
            globals: [Geo],
        }
    }

    #[test]
    fn json_values_cross_through_serde() {
        let platform = Maps::platform(DefaultPlatform::default());
        j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
            let rt = Maps::runtime(set, Executor::default()).expect("runtime");
            let r = rt.eval("const m = geo.mirror({ x: 1, y: -2, tags: ['a'] }); let bad; try { geo.mirror({ x: 'no' }); } catch (e) { bad = e instanceof TypeError; } [m.x, m.y, m.tags.join('+'), bad].join()", "t.js").expect("runs");
            assert_eq!(rt.text(&r), "-1,2,a+mirrored,true");
        });
    }
}

struct Shown;

#[j8::object("shown", enumerable)]
impl Shown {
    fn twice(x: f64) -> f64 {
        x * 2.0
    }

    #[js(getter)]
    fn answer() -> f64 {
        42.0
    }
}

struct Partly;

#[j8::object("partly")]
impl Partly {
    #[js(enumerable)]
    fn seen() -> f64 {
        1.0
    }

    fn hidden() -> f64 {
        2.0
    }
}

j8::runtime! {
    Enumerables {
        globals: [Shown, Partly],
    }
}

#[test]
fn enumerable_object_methods_are_copied_by_spread() {
    let platform = Enumerables::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Enumerables::runtime(set, Executor::default()).expect("runtime");
        let r = rt
            .eval("const copy = { ...shown }; [Object.keys(shown).join(), copy.twice(4), copy.answer, Object.keys(partly).join(), Object.assign({}, partly).seen()].join(' ')", "spread.js")
            .expect("script runs");
        assert_eq!(rt.text(&r), "twice,answer 8 42 seen 1");
    });
}

struct Gate;

#[j8::object("gate")]
impl Gate {
    fn set<'scope>(a: &mut Scope<'scope, '_>, gate: Value<'scope>) {
        a.set_code_gate(gate.as_object());
    }
}

j8::runtime! {
    Gated {
        globals: [Gate],
    }
}

#[test]
fn a_gate_is_asked_before_text_or_bytes_become_code() {
    let platform = Gated::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Gated::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const asked = [], tried = [];
            const Trusted = class { constructor(text) { this.text = text } };
            gate.set((kind, ...rest) => {
                asked.push([kind, ...rest.map((r) => r instanceof Trusted ? '<' + r.text + '>' : typeof r === 'object' ? 'object' : r)].join(' '));
                if (kind === 'wasm' || /\\bno\\b/.test(rest[0].text ?? rest[0])) throw new EvalError('refused');
                return kind === 'eval' && rest[0] instanceof Trusted ? rest[0].text : typeof rest[0] === 'string' ? rest[0] : undefined;
            });
            const attempt = (f) => { try { tried.push(f()) } catch (e) { tried.push(e.name) } };
            function direct(code) { const local = 7; return eval(code) }
            const indirect = eval, plain = {};
            attempt(() => direct('local + 1'));
            attempt(() => direct(new Trusted('local + 2')));
            attempt(() => direct('no'));
            attempt(() => direct(plain) === plain);
            attempt(() => direct(5));
            attempt(() => indirect('typeof local'));
            attempt(() => indirect(new Trusted('1 + 1')));
            attempt(() => indirect('no'));
            attempt(() => new Function('a', 'return a')(3));
            attempt(() => Function('no'));
            attempt(() => (async () => {}).constructor('no'));
            attempt(() => new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])));
            attempt(() => WebAssembly.validate(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])));
            const before = asked.length;
            for (const answer of [undefined, null, false, {}]) {
                gate.set(() => answer);
                attempt(() => direct('1'));
                attempt(() => indirect('1'));
            }
            gate.set(undefined);
            attempt(() => eval('\"no\"'));
            [tried.join(), asked.length === before, asked.filter((a) => a.startsWith('function'))[0].replace(/\\s+/g, ' '), asked.slice(0, 2).join(';')].join('|');
        ";
        let r = rt.eval(src, "gate.js").expect("runs");
        assert_eq!(
            rt.text(&r),
            "8,9,EvalError,true,5,undefined,2,EvalError,3,EvalError,EvalError,EvalError,true,EvalError,EvalError,EvalError,EvalError,EvalError,EvalError,EvalError,EvalError,no|true|function (function anonymous(a ) { return a }) a return a|eval local + 1;eval <local + 2>"
        );
    });
}
