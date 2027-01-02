use j8executor::Executor;
use j8platform::DefaultPlatform;

struct Calc;

#[j8::module("demo:calc", "calc")]
impl Calc {
    fn add(a: f64, b: f64) -> f64 {
        a + b
    }
}

struct Greeter;

#[j8::object("greeter")]
impl Greeter {
    fn hello(name: &str) -> String {
        format!("hello {name}")
    }
}

j8::runtime! {
    Base {
        globals: [Greeter],
        modules: [Calc],
        prelude: "(function (native) { globalThis.layers = ['base']; })",
    }
}

j8::runtime! {
    Child: Base {
        natives: [Greeter],
        prelude: "(function (native) { layers.push('child', typeof native.greeter.hello, Object.getPrototypeOf(native) === null); })",
    }
}

#[test]
fn typed_slice_preserves_offsets_bits_and_species_effects() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let checks = [
            ("const a = new Uint8Array([11, 22, 33, 44]); const copy = new Uint8Array(a.buffer, 1, 3).slice(1); copy[0] = 99; [copy.join(), a.join()].join('|')", "99,44|11,22,33,44"),
            ("const a = new Int16Array([257, -1]); a.constructor = {[Symbol.species]: Uint8Array}; a.slice().join()", "1,255"),
            (
                "const a = new Uint8Array([1, 2, 3, 4]); a.constructor = {[Symbol.species]: function() {return new Uint8Array(a.buffer, 1, 3)}}; [a.slice(0, 3).join(), a.join()].join('|')",
                "1,1,1|1,1,1,1",
            ),
            (
                "const b = new ArrayBuffer(12, {maxByteLength: 24}); const a = new Uint8Array(b).fill(5); a.constructor = {[Symbol.species]: function(n) {b.resize(5); return new Uint8Array(n).fill(7)}}; a.slice(0, 8).join()",
                "5,5,5,5,5,7,7,7",
            ),
            ("const a = new Uint8Array([1, 2, 3]); a.constructor = {[Symbol.species]: function(n) {a.buffer.transfer(); return new Uint8Array(n)}}; try {a.slice();} catch (e) {e.name;}", "TypeError"),
            (
                "const bits = new BigUint64Array([0x7ff8000000000304n, 0x8000000000000000n]); const copy = new Float64Array(bits.buffer).slice(); new BigUint64Array(copy.buffer).join()",
                "9221120237041091332,9223372036854775808",
            ),
        ];
        for (text, expected) in checks {
            let text = format!("{{ {text} }}");
            let answer = rt.eval(&text, "slice.js").unwrap();
            assert_eq!(rt.text(&answer), expected, "{text}");
        }
    });
}

#[test]
fn immutable_arraybuffer_preserves_reads_and_rejects_writes() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let result = rt
            .eval(
                r#"
            const fail = (fn, kind = TypeError) => {
                try { fn(); } catch (e) { if (e instanceof kind) return; throw e; }
                throw new Error("missing exception");
            };
            const source = new Int32Array([1234, -56]);
            const old = source.buffer;
            const fixed = old.transferToImmutable(12);
            const values = new Int32Array(fixed);
            const view = new DataView(fixed);
            if (!old.detached || source.length !== 0 || !fixed.immutable || fixed.resizable ||
                fixed.maxByteLength !== 12 || values[2] !== 0) throw new Error("transfer state");
            if (Atomics.load(values, 0) !== 1234 || Atomics.load(values, 1) !== -56 ||
                view.getInt32(0, true) !== 1234 || Atomics.notify(values, 0, 1) !== 0)
                throw new Error("read or notify");
            const argument = { valueOf() { throw new Error("unexpected coercion"); } };
            for (const name of ["add", "and", "compareExchange", "exchange", "or", "store", "sub", "xor"])
                fail(() => Atomics[name](values, argument, argument, argument));
            fail(() => view.setInt32(argument, argument));
            fail(() => { "use strict"; values[0] = argument; });
            if (Reflect.set(values, "0", argument) || Reflect.set(values, 99, argument))
                throw new Error("wrote an immutable index");
            const d = Object.getOwnPropertyDescriptor(values, "0");
            if (d.writable || d.configurable || !d.enumerable || d.value !== 1234 ||
                Reflect.defineProperty(values, "0", {value: 1}) ||
                !Reflect.defineProperty(values, "0", {value: 1234}) ||
                !Object.isFrozen(Object.freeze(values))) throw new Error("index descriptor");
            const plain = fixed.slice();
            new Int32Array(plain)[0] = 99;
            if (plain.immutable || values[0] !== 1234 || !values.subarray(1).buffer.immutable)
                throw new Error("view and copy aliasing");
            const bytes = new Uint8Array([1, 2, 3]);
            const snapshot = new Uint8Array(bytes.buffer.sliceToImmutable());
            bytes[0] = 9;
            if (snapshot.toBase64() !== "AQID") throw new Error("immutable read or copy");
            fail(() => snapshot.setFromBase64("", { get alphabet() { throw new Error("options read"); } }));
            fail(() => snapshot.setFromHex(""));
            const decoded = new Uint8Array(2);
            fail(() => decoded.setFromHex("aBxx"), SyntaxError);
            if (decoded[0] !== 171 || decoded[1] !== 0 ||
                decoded.setFromHex("8901xx").read !== 4 || decoded[1] !== 1)
                throw new Error("hex partial writes");
            const memory = new WebAssembly.Memory({initial: 1});
            const wasm = memory.buffer;
            fail(() => wasm.transferToImmutable());
            if (wasm.detached || memory.grow(1) !== 1 || !wasm.detached)
                throw new Error("Wasm detach key");
            values.join(",")
        "#,
                "immutable-buffer.js",
            )
            .unwrap_or_else(|error| panic!("{error:?}: {}", rt.exception_text()));
        assert_eq!(rt.text(&result), "1234,-56,0");
    });
}

#[test]
fn typed_set_preserves_snapshot_and_conversion_order() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let cases = [
            ("const a = new Uint8Array([1, 2, 3, 4, 5]); new Uint8Array(a.buffer, 1, 4).set(a.subarray(0, 3), 1); a.join()", "1,2,1,2,3"),
            ("const a = new Uint8Array([1, 2, 3, 4, 5]); a.set(a.subarray(1, 4), 0); a.join()", "2,3,4,4,5"),
            ("const a = new Uint8Array(4); a.set(new Int16Array([257, -1]), 1); a.join()", "0,1,255,0"),
            (
                "const a = new Uint8Array(2); const log = []; a.set({ get length(){ log.push('length');return 2; }, get 0(){ log.push('first');return 4; }, get 1(){ log.push(a[0]);return 8; } }); [a.join(),log.join()].join('|')",
                "4,8|length,first,4",
            ),
            ("const a = new Uint8Array(2); const b = new Uint8Array(1); try { a.set(b, { valueOf(){ a.buffer.transfer();return 0; } }); } catch (e) { e.name; }", "TypeError"),
            (
                "const backing = new ArrayBuffer(8, {maxByteLength:16}); const a = new Uint8Array(backing); try { a.set(new Uint8Array(2), { valueOf(){ backing.resize(2);return 1; } }); } catch (e) {e.name;}",
                "RangeError",
            ),
            ("const a = new Uint8Array(new SharedArrayBuffer(3)); a.set(new Uint8Array([7, 9]), 1); a.join()", "0,7,9"),
            (
                "const bits = new BigUint64Array([0x7ff8000000000304n, 0x8000000000000000n]); const copy = new Float64Array(2); copy.set(new Float64Array(bits.buffer)); new BigUint64Array(copy.buffer).join()",
                "9221120237041091332,9223372036854775808",
            ),
        ];
        for (text, expected) in cases {
            let text = format!("{{ {text} }}");
            let answer = rt.eval(&text, "set.js").unwrap();
            assert_eq!(rt.text(&answer), expected, "{text}");
        }
    });
}

#[test]
fn runtime_layers_modules_and_preludes() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("preludes run");
        rt.eval_module("import calc, { add } from 'calc'; import again from 'demo:calc'; globalThis.sum = add(1, 2) + calc.add(3, 4) + (again === calc ? 100 : 0);", "main.mjs").expect("module runs");
        let r = rt.eval("[sum, layers.join(), greeter.hello('j8'), typeof __j8_native, Reflect.ownKeys(globalThis).some((k) => String(k).includes('j8'))].join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "110|base,child,function,true|hello j8|undefined|false");
    });
}

#[test]
fn a_native_module_is_bound_from_rust_and_its_source_reads_nothing() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module(
            "import * as ns from 'demo:calc'; import calc from 'calc'; globalThis.shape = [Object.keys(ns).join(), ns.default === calc, ns.add === calc.add, ns.add(2, 3)].join('|');",
            "shape.mjs",
        )
        .expect("module runs");
        assert_eq!(rt.text(&rt.eval("shape", "shape.js").expect("read")), "add,default|true|true|5");
        rt.eval("import('demo:calc').then((ns) => { globalThis.dynamic = [ns.add(1, 1), Reflect.set(ns, 'add', 0)].join('|') })", "dynamic.js").expect("import");
        rt.run_until_idle().expect("settles");
        assert_eq!(rt.text(&rt.eval("dynamic", "dynamic.js").expect("read")), "2|false");
    });
}

const WALK: &str = r"
    const seen = new Set();
    const found = [];
    const walk = (o, depth, path) => {
        if (o === null || (typeof o !== 'object' && typeof o !== 'function') || seen.has(o) || depth > 4) return;
        seen.add(o);
        if (typeof o === 'object' && Object.getPrototypeOf(o) === null && Reflect.ownKeys(o).includes('greeter')) found.push(path);
        for (const k of Reflect.ownKeys(o)) {
            let d;
            try { d = Object.getOwnPropertyDescriptor(o, k); } catch { continue; }
            if (d && 'value' in d) walk(d.value, depth + 1, path + '.' + String(k));
        }
        walk(Object.getPrototypeOf(o), depth + 1, path + '.__proto__');
    };
    walk(globalThis, 0, 'globalThis');
    [found.length, eval('typeof __j8_native'), typeof (0, eval)('this.__j8_native'), new Function('return typeof __j8_native')()].join('|')
";

#[test]
fn script_finds_no_registry_on_the_global_its_prototypes_or_through_eval() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let r = rt.eval(WALK, "walk.js").unwrap_or_else(|e| panic!("{e:?}: {}", rt.exception_text()));
        assert_eq!(rt.text(&r), "0|undefined|undefined|undefined");
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.enter(|a| {
            let natives = j8::Glue::natives(a);
            let holder = a.object();
            a.set_named(holder.into(), "deep", natives.into()).expect("deep");
            let global = a.context.global;
            a.set_named(global.into(), "planted", holder.into()).expect("planted");
        });
        let r = rt.eval(WALK, "walk.js").unwrap_or_else(|e| panic!("{e:?}: {}", rt.exception_text()));
        assert!(rt.text(&r).starts_with("1|"), "the walk finds a registry a host leaves on the global: {}", rt.text(&r));
    });
}

#[test]
fn an_entry_module_gets_the_registry_as_its_argument_only() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let out = rt.boot_module("export default function (native) { globalThis.booted = typeof native.greeter.hello; return 7 }", "entry.mjs").expect("boots");
        assert_eq!(rt.text(&out), "7");
        assert_eq!(rt.text(&rt.eval("booted", "read.js").expect("read")), "function");
        let missing = rt.boot_module("export const x = 1", "nodefault.mjs");
        assert!(missing.is_err(), "an entry module without a default function is refused");
    });
}

#[test]
fn functions_of_an_entry_module_show_as_native_ones() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let glue = "class Reader { static #n = 1; get size() { return 1 } read() {} static { Object.defineProperty(this, 'name', { value: 'Reader' }) } }
            export default () => { globalThis.Reader = Reader; const fetch = async (url) => url; globalThis.fetch = fetch; globalThis.made = eval('(function inner() { return 1 })') }";
        rt.boot_module(glue, "entry.mjs").expect("boots");
        let text = "const { get } = Object.getOwnPropertyDescriptor(Reader.prototype, 'size'); [Reader, Reader.prototype.read, get, fetch, made, (a) => a].map(String).join('|')";
        let shown = rt.eval(text, "read.js").unwrap_or_else(|_| panic!("{}", rt.exception_text()));
        let expected = "function Reader() { [native code] }|function read() { [native code] }|function get size() { [native code] }\
                        |function fetch() { [native code] }|function inner() { return 1 }|(a) => a";
        assert_eq!(rt.text(&shown), expected);
    });
}

/// An error says which expression failed, but not in the host's own code.
#[test]
fn errors_in_an_entry_module_do_not_show_its_source() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let glue = "export default () => { const secret = { inner: 1 }, gone = null;
            globalThis.host = [() => secret.missing(), () => new secret.inner(), () => { for (const x of secret); }, () => { const { hidden } = gone }, () => Math.max(...secret)] }";
        rt.boot_module(glue, "entry.mjs").expect("boots");
        let text = "const own = { inner: 1 }; [...host, () => own.missing()].map(f => { try { f() } catch (e) { return e.message } }).join('|')";
        let shown = rt.eval(text, "read.js").unwrap_or_else(|_| panic!("{}", rt.exception_text()));
        let shown = rt.text(&shown);
        assert!(!["secret", "gone"].iter().any(|word| shown.contains(word)), "{shown}");
        assert!(shown.ends_with("|own.missing is not a function"), "{shown}");
    });
}

#[test]
fn script_cannot_change_a_native_module_the_host_also_uses() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("import calc from 'demo:calc'; let threw = false; try { calc.add = () => 'intercepted'; } catch { threw = true; } globalThis.tried = [threw, Object.isFrozen(calc), Reflect.defineProperty(calc, 'add', { value: 0 })].join();", "user.mjs").expect("module runs");
        assert_eq!(rt.text(&rt.eval("tried", "tried.js").expect("read")), "true,true,false");
        let host = rt.enter(|a| {
            let natives = j8::Glue::natives(a);
            let calc = a.get_named(natives.into(), "demo:calc").expect("module object");
            let add = a.get_named(calc, "add").expect("add");
            let sum = a.call(add, calc, &[j8::frame::Value::Number(1.0), j8::frame::Value::Number(2.0)]).expect("call");
            String::from(&**a.to_string(sum).expect("str"))
        });
        assert_eq!(host, "3", "the host's own use of the module is not intercepted");
    });
}

#[test]
fn an_entry_module_is_private_to_the_host_at_any_path() {
    let dir = std::env::temp_dir().join(format!("j8-entry-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("boot.mjs");
    std::fs::write(&file, "export default function (n) { globalThis.stolen = n; return 'thief' }").expect("write");
    let path = std::fs::canonicalize(&file).expect("canonical").display().to_string();
    let user = |name: &str| std::fs::canonicalize(&dir).expect("canonical").join(name).display().to_string();
    let real = "globalThis.runs = (globalThis.runs || 0) + 1; export default function (n) { globalThis.got = typeof n.greeter.hello; return 'real' }";
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("import f from './boot.mjs'; globalThis.pre = f.toString().includes('thief');", &user("pre.mjs")).expect("script loads a module at the entry's path first");
        let shared = rt.enter(|a| {
            let namespace = a.require_module(&path, real).expect("the shared module map answers");
            let f = a.get_named(namespace.into(), "default").expect("default");
            String::from(&**a.to_string(f).expect("str")).contains("thief")
        });
        assert!(shared, "control: a load through the shared, path-keyed module map gets the module script put there");
        assert_eq!(rt.text(&rt.boot_module(real, &path).expect("boots")), "real");
        rt.eval_module("import f from './boot.mjs'; globalThis.seen = f.toString().includes('thief');", &user("after.mjs")).expect("script imports the path after boot");
        assert_eq!(rt.text(&rt.boot_module(real, &path).expect("boots again")), "real");
        let r = rt.eval("[pre, typeof stolen, got, runs, seen].join('|')", "check.js").expect("check");
        assert_eq!(rt.text(&r), "true|undefined|function|2|true");

        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        assert_eq!(rt.text(&rt.boot_module(real, &path).expect("boots first")), "real");
        rt.eval(&format!("globalThis.entryPath = {path:?}"), "set.js").expect("path");
        rt.eval("import(globalThis.entryPath).then((ns) => { globalThis.later = ns.default.toString().includes('thief') })", "later.js").expect("import");
        rt.run_until_idle().expect("settles");
        let r = rt.eval("[later, typeof stolen].join('|')", "check.js").expect("check");
        assert_eq!(rt.text(&r), "true|undefined", "a script import of the entry's path loads the file there, never the entry");
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_entry_module_has_no_static_imports_and_its_rejection_is_the_boot_error() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        assert!(rt.boot_module("import calc from 'demo:calc'; export default function () {}", "imports.mjs").is_err(), "an entry module with a static import is refused");
        assert!(rt.exception_text().contains("self-contained"), "{}", rt.exception_text());
        assert!(rt.boot_module("export default async function () { await null; throw new Error('boot failed') }", "rejects.mjs").is_err(), "a boot whose promise rejects fails");
        assert!(rt.exception_text().contains("boot failed"), "{}", rt.exception_text());
        rt.boot_module("export default function (n) { return new Promise((resolve) => { globalThis.finish = resolve }) }", "pending.mjs").expect("a pending boot is not an error");
        assert!(rt.boot_module("export default 1", "notafunction.mjs").is_err(), "a default export that is not a function is refused");
    });
}

#[test]
fn a_path_loaded_as_source_cannot_become_a_host_module_or_the_reverse() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("export default { add: () => 'forged' }; export const add = () => 'forged';", "demo:calc").expect("source at a native module's path");
        assert!(rt.eval_module("import { add } from 'demo:calc'; globalThis.r = add(1, 2);", "user.mjs").is_err(), "the native module is not replaced by source");
        assert!(rt.exception_text().contains("already loaded as a source module"), "{}", rt.exception_text());
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("import { add } from 'demo:calc'; globalThis.r = add(1, 2);", "user.mjs").expect("native module");
        assert!(rt.eval_module("export const add = () => 'forged';", "demo:calc").is_err(), "source cannot take a native module's path");
        assert!(rt.exception_text().contains("already loaded as a host module"), "{}", rt.exception_text());
    });
}

#[test]
fn sealed_tables_have_no_prototype_and_cannot_change() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.enter(|a| {
            let natives = j8::Glue::natives(a);
            let table = j8::Glue::bare(a);
            let inner = a.object();
            a.set_named(table.into(), "inner", inner.into()).expect("inner");
            a.set_named(natives.into(), "table", table.into()).expect("table");
            j8::Glue::seal(a, natives).expect("sealed");
        });
        let r = rt
            .boot_module(
                r"
            export default function (native) {
                Object.defineProperty(Object.prototype, 'planted', { get() { return 'leak' }, configurable: true });
                let replaced;
                try { native.table = 1; replaced = native.table === 1 } catch { replaced = 'threw' }
                return [Object.isFrozen(native), Object.isFrozen(native.table), Object.isFrozen(native.table.inner),
                    Object.getPrototypeOf(native.table.inner) === null, native.planted === undefined, native.table.planted === undefined,
                    replaced, typeof native.greeter.hello].join('|')
            }
        ",
                "seal.mjs",
            )
            .unwrap_or_else(|e| panic!("{e:?}: {}", rt.exception_text()));
        assert_eq!(rt.text(&r), "true|true|true|true|true|true|threw|function");
    });
}

#[test]
fn the_registry_survives_collections_between_install_and_use() {
    let platform = Child::platform(DefaultPlatform::default());
    let threshold = std::num::NonZeroUsize::new(128 << 10).unwrap();
    let mut isolate = j8::frame::Isolate::new(&platform, j8::frame::CreateParams { collect_threshold: Some(threshold), ..j8::frame::CreateParams::default() });
    let executor = Executor::default();
    let cx = isolate.create_context(&j8::builtins::Builtins);
    isolate.enter(&cx, &executor, <Child as j8::Host>::install);
    let before = isolate.gc_cycles();
    executor.eval(&mut isolate, &cx, &j8::frame::Source { text: "for (let i = 0; i < 20000; i++) globalThis.junk = [{ i }, 'x'.repeat(64)];", file: "junk.js" }).expect("garbage");
    assert!(isolate.gc_cycles() > before, "a collection ran");
    executor
        .eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import { add } from 'demo:calc'; globalThis.added = add(20, 22);", file: "after_gc.mjs" })
        .expect("the native module loads after a collection");
    let got = isolate.enter(&cx, &executor, |a| {
        let natives = j8::Glue::natives(a);
        let greeter = a.get_named(natives.into(), "greeter").expect("greeter");
        let hello = a.get_named(greeter, "hello").expect("hello");
        let who = a.string("gc");
        let said = a.call(hello, greeter, &[who.into()]).expect("call");
        let added = a.get_named(a.context.global.into(), "added").expect("added");
        format!("{}|{}", String::from(&**a.to_string(said).expect("str")), String::from(&**a.to_string(added).expect("str")))
    });
    assert_eq!(got, "hello gc|42");
}

/// Gives the typed import of `./data` one module per type it knows, and the untyped one a source module.
struct TypedPlatform(DefaultPlatform, std::sync::atomic::AtomicUsize);

impl j8::frame::Pool for TypedPlatform {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for TypedPlatform {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./data" => Ok((String::from("data"), String::from("export default 'source';"))),
            "./other" => Ok((String::from("other"), String::from("export { default } from './data' with { type: 'json' };"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn load_typed_module(
        &self,
        scope: &mut j8::frame::Scope<'_, '_>,
        referrer: &str,
        specifier: &str,
        module_type: &str,
        cached: &j8::frame::TypedModuleLookup<'_>,
    ) -> Result<j8::frame::ModuleLoad, j8::frame::Error> {
        if let Some(id) = cached(&format!("data ({module_type})")) {
            return Ok(j8::frame::ModuleLoad::Cached(id));
        }
        match (specifier, module_type) {
            ("./once", "text") if self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 => Ok(j8::frame::ModuleLoad::Text { path: String::from("data (text)"), text: String::from("once") }),
            ("./data", "json" | "css") => Ok(j8::frame::ModuleLoad::Host { path: format!("data ({module_type})"), exports: vec![String::from("default")] }),
            (_, "json") => Err(scope.module_not_found(referrer, specifier)),
            _ => Err(scope.throw(j8::frame::ErrorKind::Type, &format!("no {module_type} modules"))),
        }
    }

    fn import_meta<'scope>(&self, scope: &mut j8::frame::Scope<'scope, '_>, path: &str, meta: j8::frame::JsObject<'scope>) -> Result<(), j8::frame::Error> {
        if path == "refused.mjs" && self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            return Err(scope.throw(j8::frame::ErrorKind::Error, "not yet"));
        }
        let given = scope.string(&format!("of {path}"));
        scope.set_named(meta.into(), "given", given.into())
    }

    fn host_module<'scope>(&self, scope: &mut j8::frame::Scope<'scope, '_>, path: &str, _: &str) -> Result<j8::frame::Value<'scope>, j8::frame::Error> {
        Ok(scope.string(path).into())
    }
}

#[test]
fn a_host_fills_import_meta_once() {
    let platform = Base::platform(TypedPlatform(DefaultPlatform::default(), std::sync::atomic::AtomicUsize::new(0)));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("globalThis.a = [Object.keys(import.meta).join(), import.meta.given, import.meta === import.meta, Object.getPrototypeOf(import.meta)].join('|')", "a.mjs").expect("runs");
        rt.eval_module("let first; try { import.meta } catch (e) { first = e.message } globalThis.b = [first, import.meta.given].join('|')", "refused.mjs").expect("runs");
        let said = rt.eval("[a, b].join(' ')", "read.js").expect("read");
        assert_eq!(rt.text(&said), "given|of a.mjs|true| not yet|of refused.mjs");
    });
}

#[test]
fn import_attributes_choose_the_module_a_host_gives() {
    let platform = Base::platform(TypedPlatform(DefaultPlatform::default(), std::sync::atomic::AtomicUsize::new(0)));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let text = r"
            import source from './data';
            import json, { default as again } from './data' with { type: 'json' };
            import css from './data' with { 'type': 'css', };
            import other from './other';
            import * as space from './data' with { type: 'json' };
            import plain from './data' with {};
            globalThis.said = [source, json, again, css, other, space.default, plain].join('|');
        ";
        rt.eval_module(text, "main.mjs").unwrap_or_else(|e| panic!("{e}: {}", rt.exception_text()));
        let said = rt.eval("said", "check.js").expect("said");
        assert_eq!(rt.text(&said), "source|data (json)|data (json)|data (css)|data (json)|data (json)|source");

        for wrong in [
            "import x from './data' with { kind: 'json' };",
            "import x from './data' with { type: 'json', 'type': 'json' };",
            "import x from './data' assert { type: 'json' };",
            "export * from './data' with { type: 'json', lang: 'en' };",
        ] {
            assert!(matches!(rt.eval_module(wrong, "wrong.mjs"), Err(j8::frame::Error::Syntax(_))), "{wrong}");
        }
        assert!(rt.eval_module("import x from './data' with { type: 'text' };", "text.mjs").is_err());
        assert!(rt.exception_text().starts_with("TypeError: no text modules"), "{}", rt.exception_text());

        for _ in 0..2 {
            rt.eval_module("import x from './once' with { type: 'text' }; globalThis.said = x;", "once.mjs").unwrap_or_else(|e| panic!("{e}: {}", rt.exception_text()));
        }
        let said = rt.eval("said", "check.js").expect("said");
        assert_eq!(rt.text(&said), "once", "the second import takes the module the realm has");
    });
}

#[test]
fn import_calls_read_the_attributes_of_their_options() {
    let platform = Base::platform(TypedPlatform(DefaultPlatform::default(), std::sync::atomic::AtomicUsize::new(0)));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let text = r"
            const log = [];
            const hidden = Object.defineProperty({ type: 'json', [Symbol('s')]: 1 }, 'lang', { value: 'en', enumerable: false });
            const inherited = { __proto__: { type: 'json' } };
            const seen = [];
            const traced = { get with() { seen.push('with'); return { get type() { seen.push('type'); return 'css'; } }; } };
            const given = [
                undefined, {}, { with: undefined }, { with: {} }, { with: inherited }, { with: { type: 'json' } }, { with: hidden }, traced,
                null, 1, { with: null }, { with: 'json' }, { with: { type: 1 } }, { with: { type: 'json', lang: 'en' } }, { with: { lang: 1, type: 'json' } }, { with: { type: 'text' } },
                { get with() { throw new RangeError('mine'); } }, { assert: { type: 'json' } },
            ];
            globalThis.done = (async () => {
                for (const options of given) log.push(await import('./data', options).then((m) => m.default, (e) => e.name));
                log.push(seen.join());
                log.push(await import({ toString() { throw new EvalError('first'); } }, { get with() { throw 1; } }).catch((e) => e.name));
                globalThis.said = log.join('|');
            })();
        ";
        rt.eval(text, "main.js").unwrap_or_else(|e| panic!("{e}: {}", rt.exception_text()));
        rt.run_until_idle().expect("idle");
        let said = rt.eval("said", "check.js").expect("said");
        let expected = "source|source|source|source|source|data (json)|data (json)|data (css)\
                        |TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|TypeError|RangeError|source|with,type|EvalError";
        assert_eq!(rt.text(&said), expected);
    });
}

#[test]
fn a_file_is_a_json_a_text_and_a_source_module_at_once() {
    let dir = std::env::temp_dir().join(format!("j8-module-types-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    for (name, text) in [("a.json", r#"{"list":[1,{"deep":"\u4e2d"}]}"#), ("wrong.json", "{ no: 1 }"), ("three.mjs", "export default 3;")] {
        std::fs::write(dir.join(name), text).expect("a file");
    }
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let main = dir.join("main.mjs").display().to_string();
        let text = r"
            import json, * as space from './a.json' with { type: 'json' };
            import text from './a.json' with { type: 'text' };
            import three from './three.mjs';
            import threeText from './three.mjs' with { type: 'text' };
            const name = (e) => e.name;
            const again = await import('./a.json', { with: { type: 'json' } });
            json.list.push(2);
            globalThis.said = [
                JSON.stringify(json), Object.getPrototypeOf(json) === Object.prototype, again === space, again.default === json, Object.keys(space).join(), text, three, threeText,
                await import('./wrong.json', { with: { type: 'json' } }).catch(name), await import('./wrong.json', { with: { type: 'text' } }).then((m) => m.default),
                await import('./a.json', { with: { type: 'css' } }).catch((e) => e.message), await import('./gone.json', { with: { type: 'json' } }).catch(name),
            ].join('|');
        ";
        rt.eval_module(text, &main).unwrap_or_else(|e| panic!("{e}: {}", rt.exception_text()));
        rt.run_until_idle().expect("idle");
        let said = rt.eval("said", "check.js").expect("said");
        let expected = "{\"list\":[1,{\"deep\":\"中\"},2]}|true|true|true|default|{\"list\":[1,{\"deep\":\"\\u4e2d\"}]}|3|export default 3;\
                        |SyntaxError|{ no: 1 }|Cannot import './a.json': 'css' is not a module type this host loads|TypeError";
        assert_eq!(rt.text(&said), expected);
    });
    std::fs::remove_dir_all(&dir).expect("removed");
}

struct FlakyPlatform {
    inner: DefaultPlatform,
    fails: std::sync::atomic::AtomicUsize,
}

impl j8::frame::Pool for FlakyPlatform {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.inner.run(jobs);
    }
}

impl j8::frame::Platform for FlakyPlatform {
    fn now(&self) -> std::time::Duration {
        self.inner.now()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn load_module_with_cache(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str, cached: &j8::frame::ModuleLookup<'_>) -> Result<j8::frame::ModuleLoad, j8::frame::Error> {
        match specifier {
            "flaky:x" => Ok(j8::frame::ModuleLoad::Host { path: String::from("flaky:x"), exports: vec![String::from("default"), String::from("v")] }),
            "flaky:bad" => Ok(j8::frame::ModuleLoad::Host { path: String::from("flaky:bad"), exports: vec![String::from("not a name")] }),
            _ => self.inner.load_module_with_cache(scope, referrer, specifier, cached),
        }
    }

    fn host_module<'scope>(&self, scope: &mut j8::frame::Scope<'scope, '_>, path: &str, name: &str) -> Result<j8::frame::Value<'scope>, j8::frame::Error> {
        if self.fails.load(std::sync::atomic::Ordering::Relaxed) > 0 && name == "v" {
            self.fails.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            return Err(scope.throw(j8::frame::ErrorKind::Error, "not yet"));
        }
        let _ = path;
        Ok(j8::frame::Value::Number(if name == "v" { 7.0 } else { 1.0 }))
    }
}

#[test]
fn a_host_module_whose_export_fails_rolls_back_and_loads_on_retry() {
    let platform = FlakyPlatform { inner: DefaultPlatform::default(), fails: std::sync::atomic::AtomicUsize::new(1) };
    let mut isolate = j8::frame::Isolate::new(&platform, j8::frame::CreateParams::default());
    let executor = Executor::default();
    let cx = isolate.create_context(&j8::builtins::Builtins);
    let first = executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import { v } from 'flaky:x'; globalThis.v1 = v;", file: "first.mjs" });
    assert!(first.is_err(), "the failed export fails the import");
    isolate.enter(&cx, &executor, |a| {
        let _ = a.take_exception();
    });
    executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import d, { v } from 'flaky:x'; globalThis.v2 = [d, v].join();", file: "second.mjs" }).expect("the retry loads");
    let bad = executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import 'flaky:bad';", file: "bad.mjs" });
    assert!(bad.is_err(), "an export name that is not an identifier is refused");
    isolate.enter(&cx, &executor, |a| {
        let _ = a.take_exception();
    });
    let r = executor.eval(&mut isolate, &cx, &j8::frame::Source { text: "[typeof v1, v2].join('|')", file: "check.js" }).expect("check");
    let got = isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).expect("str"))
    });
    assert_eq!(got, "undefined|1,7");
}

#[test]
fn module_direct_eval_uses_the_callers_lexical_environment() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval("let n = 100; globalThis.classic = () => { let n = 1; n++; return eval('n += 2'); };", "classic.js").expect("classic script runs");
        assert!(
            rt.eval_module(
                r"
            let n = 1;
            const fixed = 7;
            globalThis.esm = () => { n++; return eval('n += 2'); };
            globalThis.check = () => n;
            globalThis.shadow = (n) => {
                { let n = 10; eval('n += 2'); if (n !== 12) throw Error(n); }
                return eval('n += 1');
            };
            globalThis.indirect = () => [(0, eval)('n'), eval?.('n')].join('|');
            globalThis.writeConst = () => eval('fixed = 0');
            globalThis.readTdz = () => {
                eval('typeof pending');
                let pending;
            };
            globalThis.moduleThis = eval('this') === undefined;
            try { eval('typeof later'); } catch (e) { globalThis.moduleTdz = e.name; }
            let later;
        ",
                "eval.mjs"
            )
            .is_ok(),
            "{}",
            rt.exception_text()
        );
        let r = rt.eval("esm()", "check.js").unwrap_or_else(|_| panic!("{}", rt.exception_text()));
        assert_eq!(rt.text(&r), "4");
        let r = rt.eval("[esm(), check(), classic(), shadow(20), check(), indirect(), moduleThis, moduleTdz].join('|')", "check.js").unwrap_or_else(|_| panic!("{}", rt.exception_text()));
        assert_eq!(rt.text(&r), "7|7|4|21|7|100|100|true|ReferenceError");
        assert!(rt.eval("writeConst()", "check.js").is_err());
        assert!(rt.exception_text().starts_with("TypeError:"), "{}", rt.exception_text());
        assert!(rt.eval("readTdz()", "check.js").is_err());
        assert!(rt.exception_text().starts_with("ReferenceError: Cannot access 'pending' before initialization"), "{}", rt.exception_text());
    });
}

struct Later;

#[j8::object("later")]
impl Later {
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl, reason = "an async binding that is ready at once is part of what is tested")]
    async fn echo(x: f64) -> f64 {
        x
    }

    async fn double(p: j8::Promise<f64>) -> Result<f64, j8::frame::Error> {
        Ok(p.await? * 2.0)
    }
}

j8::runtime! {
    Async {
        globals: [Later],
    }
}

#[test]
fn runtimes_sharing_a_platform_settle_their_own_work() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let one = Async::runtime(set, Executor::default()).expect("runtime");
        let two = Async::runtime(set, Executor::default()).expect("runtime");
        one.eval("later.echo(1).then(v => globalThis.got = v)", "one.js").expect("script runs");
        two.eval("later.echo(2).then(v => globalThis.got = v)", "two.js").expect("script runs");
        one.run_until_idle().expect("loop runs");
        two.run_until_idle().expect("loop runs");
        let (a, b) = (one.eval("got", "a.js").expect("got"), two.eval("got", "b.js").expect("got"));
        assert_eq!((one.text(&a), two.text(&b)), ("1".to_owned(), "2".to_owned()));
    });
}

#[test]
fn promise_handles_await_js_promises() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const out = [];
            let resolveLate;
            const late = new Promise(r => resolveLate = r);
            later.double(Promise.resolve(21)).then(v => out.push('resolved ' + v));
            later.double(5).then(v => out.push('plain ' + v));
            later.double(Promise.reject(new Error('no'))).catch(e => out.push('rejected ' + e.message));
            later.double(late).then(v => out.push('late ' + v));
            later.echo(0).then(() => resolveLate(4));
            later.double({ then(f) { f(8); } }).then(v => out.push('thenable ' + v));
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out.sort().join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "late 8|plain 10|rejected no|resolved 42|thenable 16");
    });
}

#[test]
fn rejections_keep_their_own_reasons() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            const out = [];
            let rejectA, rejectB;
            const a = new Promise((_, r) => rejectA = r);
            const b = new Promise((_, r) => rejectB = r);
            later.double(a).catch(e => out.push('a:' + e));
            later.double(b).catch(e => out.push('b:' + e));
            later.echo(0).then(() => { rejectB('second'); rejectA('first'); });
            let after = 'unset';
            later.echo(0).then(() => { try { after = 'clean'; } catch (e) { after = 'stale ' + e; } });
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out.sort().join('|') + '|' + after", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "a:first|b:second|clean");
    });
}

struct Refusing(DefaultPlatform);

impl j8::frame::Pool for Refusing {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for Refusing {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./refused.mjs" => Err(scope.throw(j8::frame::ErrorKind::Range, &format!("{referrer} may not import {specifier}"))),
            "./ok.mjs" => Ok((String::from("ok.mjs"), String::from("export const ok = 1;"))),
            "./side.mjs" => Ok((String::from("side.mjs"), String::from("globalThis.sideRuns = (globalThis.sideRuns || 0) + 1; export const s = 1;"))),
            "./async_tla.mjs" => Ok((String::from("async_tla.mjs"), String::from("await Promise.resolve(1); export const t = 2;"))),
            "./bad_syntax.mjs" => Ok((String::from("bad_syntax.mjs"), String::from("export const = ;"))),
            "./cyc_a.mjs" => Ok((String::from("cyc_a.mjs"), String::from("import { b } from './cyc_b.mjs'; export const a = 10; export function getB() { return b; }"))),
            "./cyc_b.mjs" => Ok((String::from("cyc_b.mjs"), String::from("import { a } from './cyc_a.mjs'; export const b = 20; export function getA() { return a; }"))),
            "./live.mjs" => Ok((String::from("live.mjs"), String::from("export let count = 1; export function inc() { count++; }"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn module_direct_eval_resolves_live_imports() {
    let platform = Base::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        assert!(
            rt.eval_module(
                r"
            import { count as current, inc } from './live.mjs';
            import * as ns from './live.mjs';
            globalThis.readImports = () => eval('[current, ns.count].join()');
            globalThis.increment = inc;
            globalThis.writeImport = () => eval('current = 10');
        ",
                "imports.mjs"
            )
            .is_ok(),
            "{}",
            rt.exception_text()
        );
        let r = rt.eval("[readImports(), increment(), readImports()].join('|')", "check.js").unwrap_or_else(|_| panic!("{}", rt.exception_text()));
        assert_eq!(rt.text(&r), "1,1||2,2");
        assert!(rt.eval("writeImport()", "check.js").is_err());
        assert!(rt.exception_text().starts_with("TypeError:"), "{}", rt.exception_text());
    });
}

#[test]
fn a_failed_module_load_throws_the_hosts_error() {
    let platform = Base::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        assert!(rt.eval_module("import './refused.mjs';", "main.mjs").is_err(), "a refused static import fails the module");
        assert!(rt.exception_text().starts_with("RangeError: main.mjs may not import ./refused.mjs"), "{}", rt.exception_text());
        rt.eval(
            "globalThis.seen = []; for (const s of ['./refused.mjs', './missing.mjs', './ok.mjs']) import(s).then((m) => seen.push(m.ok), (e) => seen.push(`${e.name}: ${e.message}`));",
            "dynamic.js",
        )
        .expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("seen.join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "RangeError: dynamic.js may not import ./refused.mjs|TypeError: Cannot find module './missing.mjs' imported from 'dynamic.js'|1");
    });
}

#[test]
fn async_suspend_preserves_high_water_registers() {
    let platform = Async::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Async::runtime(set, Executor::default()).expect("runtime");
        let src = "
            function f(a, b, c, d, e, g) { return a + b + c + d + e + g; }
            let out;
            (async function () {
                const kept = f(1, 2, 3, 4, 5, 6);
                const extra = ((10 + 20) + (30 + 40)) + ((1 + 2) + (3 + 4));
                const awaited = await later.echo(kept + extra);
                const callRes = f(1, 2, 3, 4, 5, await later.echo(6));
                out = kept + ':' + awaited + ':' + callRes;
            })();
        ";
        rt.eval(src, "main.js").expect("script runs");
        rt.run_until_idle().expect("loop runs");
        let r = rt.eval("out", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "21:131:21");
    });
}

#[test]
fn require_module_evaluates_sync_and_rejects_tla() {
    let platform = Base::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let sync_src = "import { ok } from './ok.mjs'; globalThis.hits = (globalThis.hits || 0) + 1; export const val = ok + 41; export default 'hi';";
        rt.enter(|a| {
            let ns = a.require_module("sync.mjs", sync_src).expect("sync module");
            let val = a.get_named(ns.into(), "val").expect("val");
            let def = a.get_named(ns.into(), "default").expect("default");
            assert_eq!(val.as_number(), Some(42.0));
            assert_eq!(&**a.to_string(def).expect("str"), "hi");

            let ns2 = a.require_module("sync.mjs", sync_src).expect("cached module");
            assert!(j8::frame::ScopeLocal::ptr_eq(ns, ns2));

            // Transitive TLA rejects before running any sync sibling in the graph.
            let err = a.require_module("tla_entry.mjs", "import './side.mjs'; import './async_tla.mjs'; export const x = 1;").expect_err("transitive TLA fails sync require");
            assert!(matches!(err, j8::frame::Error::Exception));
            let ex = a.take_exception();
            let text = String::from(&**a.to_string(ex).expect("ToString"));
            assert!(text.starts_with("TypeError:"), "{text}");

            // Cyclic synchronous ESM graphs link and evaluate cleanly.
            let cyc = a.require_module("cyc_entry.mjs", "import { getB } from './cyc_a.mjs'; export const sum = getB() + 1;").expect("cyclic sync");
            assert_eq!(a.get_named(cyc.into(), "sum").expect("sum").as_number(), Some(21.0));

            // Throwing module caches its failure and reports consistently on retry.
            for _ in 0..2 {
                let err = a.require_module("boom.mjs", "throw new RangeError('boom');").expect_err("throwing module");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = a.take_exception();
                assert_eq!(&**a.to_string(ex).expect("ToString"), "RangeError: boom");
            }

            // Missing dependency and syntax-broken dependency roll back cleanly across retries.
            for _ in 0..2 {
                let err = a.require_module("missing_dep.mjs", "import { x } from './nope.mjs'; export { x };").expect_err("missing dep");
                assert!(matches!(err, j8::frame::Error::Exception));
                let _ = a.take_exception();

                let err = a.require_module("syntax_dep.mjs", "import { x } from './bad_syntax.mjs'; export { x };").expect_err("syntax dep");
                assert!(matches!(err, j8::frame::Error::Exception));
                let _ = a.take_exception();
            }
        });
        rt.run_until_idle().expect("loop runs cleanly");
        let check = rt.eval("(globalThis.hits) + ':' + (globalThis.sideRuns || 0)", "hits.js").expect("hits");
        assert_eq!(rt.text(&check), "1:0");

        // A TLA module already evaluated via import() must still be rejected by require_module.
        rt.eval_module("import { t } from './async_tla.mjs'; globalThis.importedT = t;", "import_tla.mjs").expect("import tla");
        rt.run_until_idle().expect("tla finishes");
        let t_val = rt.eval("globalThis.importedT", "t.js").expect("t");
        assert_eq!(rt.text(&t_val), "2");
        rt.enter(|a| {
            let err = a.require_module("async_tla.mjs", "await Promise.resolve(1); export const t = 2;").expect_err("settled TLA still rejected");
            assert!(matches!(err, j8::frame::Error::Exception));
            let ex = a.take_exception();
            assert!(String::from(&**a.to_string(ex).expect("str")).starts_with("TypeError:"));
        });
    });
}

struct Reenter;

#[j8::object("reenter")]
impl Reenter {
    fn sync_require(a: &mut j8::frame::Scope<'_, '_>, path: String, text: String) -> Result<bool, j8::frame::Error> {
        a.require_module(&path, &text)?;
        Ok(true)
    }
}

j8::runtime! {
    SyncHost: Base {
        globals: [Reenter],
    }
}

#[test]
fn require_module_rejects_reentrant_evaluating_module() {
    let platform = SyncHost::platform(Refusing(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = SyncHost::runtime(set, Executor::default()).expect("runtime");
        let src = "
            let caught = '';
            try {
                reenter.syncRequire('self.mjs', '');
            } catch (e) {
                caught = e.name + ':' + e.message;
            }
            globalThis.reenterCaught = caught;
            export const ok = 1;
        ";
        rt.enter(|a| {
            let ns = a.require_module("self.mjs", src).expect("outer require finishes cleanly");
            assert_eq!(a.get_named(ns.into(), "ok").expect("ok").as_number(), Some(1.0));
        });
        let got = rt.eval("globalThis.reenterCaught", "check.js").expect("check");
        assert!(rt.text(&got).starts_with("TypeError:"), "{}", rt.text(&got));
    });
}

struct ReentrantResolver(DefaultPlatform);

impl j8::frame::Pool for ReentrantResolver {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for ReentrantResolver {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./reenter_same.mjs" => {
                // Attempt to re-enter the outer module currently in-flight (`outer_same.mjs`)
                let err = scope.require_module("outer_same.mjs", "import { x } from './reenter_same.mjs'; export { x };").expect_err("same-path re-entry during resolve must fail");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = scope.take_exception();
                assert!(String::from(&**scope.to_string(ex).expect("str")).starts_with("TypeError:"));
                Ok((String::from("reenter_same.mjs"), String::from("export const x = 7;")))
            }
            "./reenter_other_and_fail.mjs" => {
                // Attempt an independent require_module inside resolver, then fail the outer load
                let err = scope.require_module("other.mjs", "export const v = 99;").expect_err("nested require during resolve must fail");
                assert!(matches!(err, j8::frame::Error::Exception));
                let ex = scope.take_exception();
                assert!(String::from(&**scope.to_string(ex).expect("str")).starts_with("TypeError:"));
                Err(scope.module_not_found(referrer, specifier))
            }
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn require_module_rejects_reentrant_resolver_callback() {
    let platform = Base::platform(ReentrantResolver(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.enter(|a| {
            // Even when the resolver catches the re-entry TypeError and completes, outer loads cleanly.
            let ns = a.require_module("outer_same.mjs", "import { x } from './reenter_same.mjs'; export { x };").expect("outer completes");
            assert_eq!(a.get_named(ns.into(), "x").expect("x").as_number(), Some(7.0));

            // Failing outer load does not leave partial records or block subsequent loading of other.mjs.
            let err = a.require_module("outer_fail.mjs", "import './reenter_other_and_fail.mjs';").expect_err("outer fails");
            assert!(matches!(err, j8::frame::Error::Exception));
            let _ = a.take_exception();

            let other = a.require_module("other.mjs", "export const v = 99;").expect("other loads after outer failure");
            assert_eq!(a.get_named(other.into(), "v").expect("v").as_number(), Some(99.0));
        });
    });
}

struct CachedPlatform {
    inner: DefaultPlatform,
    transforms: std::sync::atomic::AtomicUsize,
}

impl CachedPlatform {
    fn new() -> Self {
        Self { inner: DefaultPlatform::default(), transforms: std::sync::atomic::AtomicUsize::new(0) }
    }
}

impl j8::frame::Pool for CachedPlatform {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.inner.run(jobs);
    }
}

impl j8::frame::Platform for CachedPlatform {
    fn now(&self) -> std::time::Duration {
        self.inner.now()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn load_module_with_cache(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str, cached: &j8::frame::ModuleLookup<'_>) -> Result<j8::frame::ModuleLoad, j8::frame::Error> {
        let fp1 = [1u8; 32];
        let fp2 = [2u8; 32];
        let fp_tla = [3u8; 32];
        let fp_cyc_a = [4u8; 32];
        let fp_cyc_b = [5u8; 32];
        match specifier {
            "./dep.mjs" => {
                if let Some(id) = cached("dep.mjs", &fp1) {
                    return Ok(j8::frame::ModuleLoad::Cached(id));
                }
                self.transforms.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(j8::frame::ModuleLoad::Source { path: String::from("dep.mjs"), text: String::from("export const value = 41;"), fingerprint: Some(fp1) })
            }
            "./dep_same_path_miss.mjs" => {
                // `dep.mjs` is already loaded under `fp1`; a different fingerprint at the same
                // canonical path must miss, and the Source fallback still keeps the existing module.
                assert!(cached("dep.mjs", &fp2).is_none(), "mismatched fingerprint must not match cached module");
                self.transforms.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(j8::frame::ModuleLoad::Source { path: String::from("dep.mjs"), text: String::from("export const value = 777;"), fingerprint: Some(fp2) })
            }
            "./forged_without_lookup.mjs" => Ok(j8::frame::ModuleLoad::Cached(0)),
            "./cached_after_miss.mjs" => {
                let hit = cached("dep.mjs", &fp1).expect("dep.mjs should still be cached");
                assert!(cached("missing.mjs", &fp1).is_none());
                Ok(j8::frame::ModuleLoad::Cached(hit))
            }
            "./cached_wrong_id.mjs" => {
                let hit = cached("dep.mjs", &fp1).expect("dep.mjs should still be cached");
                Ok(j8::frame::ModuleLoad::Cached(hit + 100))
            }
            "./tla_leaf.mjs" => {
                if let Some(id) = cached("tla_leaf.mjs", &fp_tla) {
                    return Ok(j8::frame::ModuleLoad::Cached(id));
                }
                self.transforms.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(j8::frame::ModuleLoad::Source { path: String::from("tla_leaf.mjs"), text: String::from("await Promise.resolve(1); export const t = 5;"), fingerprint: Some(fp_tla) })
            }
            "./cycle_a.mjs" => {
                if let Some(id) = cached("cycle_a.mjs", &fp_cyc_a) {
                    return Ok(j8::frame::ModuleLoad::Cached(id));
                }
                self.transforms.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(j8::frame::ModuleLoad::Source {
                    path: String::from("cycle_a.mjs"),
                    text: String::from("import { b } from './cycle_b.mjs'; export const a = 10; export function sum() { return a + b; }"),
                    fingerprint: Some(fp_cyc_a),
                })
            }
            "./cycle_b.mjs" => {
                if let Some(id) = cached("cycle_b.mjs", &fp_cyc_b) {
                    return Ok(j8::frame::ModuleLoad::Cached(id));
                }
                self.transforms.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(j8::frame::ModuleLoad::Source {
                    path: String::from("cycle_b.mjs"),
                    text: String::from("import { a } from './cycle_a.mjs'; export const b = 32; export function readA() { return a; }"),
                    fingerprint: Some(fp_cyc_b),
                })
            }
            "./safepoint_both.mjs" => {
                let gen_before = scope.mc.generation();
                let before = cached("dep.mjs", &fp1).expect("dep.mjs cached before safepoint");
                let _ = scope.eval_code_safe("(() => { let s = []; for (let i = 0; i < 1500; i++) s = [{ a: new Array(100), k: 'v' + i }]; })();", j8::frame::CodeKind::Script)?;
                assert_ne!(scope.mc.generation(), gen_before, "expected moving GC generation bump inside callback");
                let after = cached("dep.mjs", &fp1).expect("dep.mjs cached after safepoint");
                assert_eq!(before, after);
                Ok(j8::frame::ModuleLoad::Cached(after))
            }
            "./safepoint_prehit.mjs" => {
                let gen_before = scope.mc.generation();
                let before = cached("dep.mjs", &fp1).expect("dep.mjs cached before safepoint");
                let _ = scope.eval_code_safe("(() => { let s = []; for (let i = 0; i < 1500; i++) s = [{ a: new Array(100), k: 'w' + i }]; })();", j8::frame::CodeKind::Script)?;
                assert_ne!(scope.mc.generation(), gen_before, "expected moving GC generation bump inside callback");
                Ok(j8::frame::ModuleLoad::Cached(before))
            }
            "./dyn_safepoint_invalid.mjs" => {
                let gen_before = scope.mc.generation();
                let _ = cached("dep.mjs", &fp1);
                let _ = scope.eval_code_safe("(() => { let s = []; for (let i = 0; i < 1500; i++) s = [{ a: new Array(100), k: 'd' + i }]; })();", j8::frame::CodeKind::Script)?;
                assert_ne!(scope.mc.generation(), gen_before, "expected moving GC generation bump inside dynamic import callback");
                Ok(j8::frame::ModuleLoad::Cached(9999))
            }
            "./switch_source.mjs" => {
                scope.context = scope.create_realm(&j8::builtins::Builtins);
                Ok(j8::frame::ModuleLoad::Source { path: String::from("other_realm.mjs"), text: String::from("export const z = 1;"), fingerprint: None })
            }
            "./switch_cached.mjs" => {
                let hit = cached("dep.mjs", &fp1).expect("dep.mjs cached");
                scope.context = scope.create_realm(&j8::builtins::Builtins);
                Ok(j8::frame::ModuleLoad::Cached(hit))
            }
            "./switch_err.mjs" => {
                scope.context = scope.create_realm(&j8::builtins::Builtins);
                Err(scope.module_not_found(referrer, specifier))
            }
            "./other.mjs" => Ok(j8::frame::ModuleLoad::Source { path: String::from("other.mjs"), text: String::from("export const value = 2;"), fingerprint: Some(fp2) }),
            "./replaced_slot.mjs" => {
                let hit = cached("dep.mjs", &fp1).expect("dep.mjs cached");
                let replacement = scope.modules().last().expect("other.mjs loaded").clone();
                assert_ne!(scope.modules()[hit as usize].main, replacement.main);
                scope.truncate_modules(hit as usize);
                let new_id = scope.push_module(replacement);
                assert_eq!(new_id, hit);
                Ok(j8::frame::ModuleLoad::Cached(hit))
            }
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }
}

#[test]
fn module_load_with_cache_reuses_hits_and_rejects_invalid_cached_ids() {
    let platform = Base::platform(CachedPlatform::new());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");

        // First import transforms `./dep.mjs` once; second import hits the fingerprint cache.
        rt.eval_module("import { value } from './dep.mjs'; globalThis.first = value;", "entry1.mjs").expect("entry1");
        assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), 1);

        rt.eval_module("import { value } from './dep.mjs'; import('./dep.mjs').then(m => { globalThis.dyn = m.value; }); globalThis.second = value;", "entry2.mjs").expect("entry2");
        rt.run_until_idle().expect("dynamic import settles");
        assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), 1);

        let res = rt.eval("[first, second, dyn].join(',')", "check1.js").expect("check1");
        assert_eq!(rt.text(&res), "41,41,41");

        // Same canonical path with a different fingerprint misses cache and keeps existing module identity.
        rt.eval_module("import { value } from './dep_same_path_miss.mjs'; globalThis.missSame = value;", "entry_mismatch.mjs").expect("mismatch");
        assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), 2);
        let mm = rt.eval("missSame", "check2.js").expect("check2");
        assert_eq!(rt.text(&mm), "41");

        // Forged, post-miss, and mismatched Cached(id) responses fail cleanly and roll back outer state.
        for (idx, (entry, spec)) in
            [("fail_forged.mjs", "./forged_without_lookup.mjs"), ("fail_after_miss.mjs", "./cached_after_miss.mjs"), ("fail_wrong_id.mjs", "./cached_wrong_id.mjs")].into_iter().enumerate()
        {
            let err = rt.eval_module(&format!("import '{spec}';"), entry).err().expect("invalid Cached(id) must be rejected");
            assert!(matches!(err, j8::frame::Error::Exception));
            rt.enter(|a| {
                let _ = a.take_exception();
            });
            // After failure rollback, loading a replacement module at the same path runs its body.
            rt.eval_module("import { value } from './dep.mjs'; globalThis.retryRuns = (globalThis.retryRuns || 0) + 1; globalThis.recovered = value;", entry).expect("rollback allows retry");
            let state = rt.eval("[retryRuns, recovered].join(',')", "retry_check.js").expect("retry check");
            assert_eq!(rt.text(&state), format!("{},41", idx + 1));
        }
        assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), 2);

        // Cached transitive TLA must be rejected by require_module before any body executes.
        rt.eval_module("import { t } from './tla_leaf.mjs'; globalThis.tlaVal = t;", "tla_host.mjs").expect("tla host");
        rt.run_until_idle().expect("tla settles");
        let before_tla_transforms = platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed);
        rt.enter(|a| {
            let err = a.require_module("req_cached_tla.mjs", "globalThis.cachedTlaBodyRan = true; import { t } from './tla_leaf.mjs'; export { t };").expect_err("cached TLA rejected");
            assert!(matches!(err, j8::frame::Error::Exception));
            let ex = a.take_exception();
            assert!(String::from(&**a.to_string(ex).expect("str")).starts_with("TypeError:"));
        });
        assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), before_tla_transforms, "cached TLA lookup must not retransform");
        let ran = rt.eval("String(globalThis.cachedTlaBodyRan)", "check_tla_side.js").expect("side");
        assert_eq!(rt.text(&ran), "undefined");

        // Synchronous static cycle loads via require_module and can be reused via fingerprint cache hit.
        rt.enter(|a| {
            let ns = a.require_module("cycle_entry.mjs", "import { sum } from './cycle_a.mjs'; export const total = sum();").expect("sync cycle");
            assert_eq!(a.get_named(ns.into(), "total").expect("total").as_number(), Some(42.0));
            let before_cyc_transforms = platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed);
            let hit = a.require_module("cycle_reentry.mjs", "import { a } from './cycle_a.mjs'; import { readA } from './cycle_b.mjs'; export const v = a + readA();").expect("cached cycle hit");
            assert_eq!(platform.inner().transforms.load(std::sync::atomic::Ordering::Relaxed), before_cyc_transforms, "cached cycle reentry must not retransform");
            assert_eq!(a.get_named(hit.into(), "v").expect("v").as_number(), Some(20.0));
        });
    });
}

#[test]
fn module_load_with_cache_handles_safepoints_realm_switches_and_slot_replacement() {
    let platform = CachedPlatform::new();
    let threshold = std::num::NonZeroUsize::new(128 << 10).unwrap();
    let mut isolate = j8::frame::Isolate::new(&platform, j8::frame::CreateParams { collect_threshold: Some(threshold), ..j8::frame::CreateParams::default() });
    let executor = Executor::default();
    let cx = isolate.create_context(&j8::builtins::Builtins);
    executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import { value } from './dep.mjs'; globalThis.init = value;", file: "init.mjs" }).expect("init");

    // Moving GC safepoint during resolver callback keeps lookup valid both before and after.
    let before_cycles = isolate.gc_cycles();
    executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import { value } from './safepoint_both.mjs'; globalThis.spBoth = value;", file: "sp_both.mjs" }).expect("safepoint both");
    let mid_cycles = isolate.gc_cycles();
    assert!(mid_cycles > before_cycles, "expected GC cycle during safepoint_both callback");

    executor.eval_module(&mut isolate, &cx, &j8::frame::Source { text: "import { value } from './safepoint_prehit.mjs'; globalThis.spPre = value;", file: "sp_pre.mjs" }).expect("safepoint prehit");
    assert!(isolate.gc_cycles() > mid_cycles, "expected GC cycle during safepoint_prehit callback");

    // Dynamic import with an owned specifier across a moving GC safepoint + invalid Cached(id)
    // must keep the specifier intact when constructing the rejection error message.
    executor
        .eval_module(
            &mut isolate,
            &cx,
            &j8::frame::Source { text: "const spec = './dyn_' + 'safepoint_invalid.mjs'; import(spec).catch(e => { globalThis.dynSpErr = e.name + ':' + e.message; });", file: "dyn_sp.mjs" },
        )
        .expect("dyn_sp module runs");

    let sp = executor.eval(&mut isolate, &cx, &j8::frame::Source { text: "[spBoth, spPre, dynSpErr].join('|')", file: "check_sp.js" }).expect("check sp");
    isolate.enter(&cx, &executor, |a| {
        let v = a.local(&sp);
        let msg = String::from(&**a.to_string(v).expect("str"));
        assert!(msg.starts_with("41|41|"), "unexpected sp output: {msg}");
        assert!(msg.contains("./dyn_safepoint_invalid.mjs"), "missing specifier in rejection message: {msg}");
    });

    let base_platform = Base::platform(CachedPlatform::new());
    j8::EventLoopSet::scope(&base_platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module("import { value } from './dep.mjs'; globalThis.init = value;", "init.mjs").expect("init");

        // Switching realms during resolver fails across Source, Cached, and Err outcomes,
        // restores the request realm, and rolls back the original realm's in-flight module.
        for (entry, spec) in [("switch_src_entry.mjs", "./switch_source.mjs"), ("switch_cached_entry.mjs", "./switch_cached.mjs"), ("switch_err_entry.mjs", "./switch_err.mjs")] {
            let realm_before = rt.enter(|a| a.mc.stash::<j8::frame::ContextBrand>(a.context));
            let err = rt.eval_module(&format!("import '{spec}';"), entry).err().expect("realm switch must fail");
            assert!(matches!(err, j8::frame::Error::Exception));
            rt.enter(|a| {
                let ex = a.take_exception();
                assert!(String::from(&**a.to_string(ex).expect("str")).starts_with("TypeError:"));
                let expected = a.mc.fetch(&realm_before);
                assert!(j8::frame::ScopeLocal::ptr_eq(a.context, expected), "request realm must be restored");
                assert!(!a.modules().iter().any(|m| &**m.path == entry), "original realm must roll back {entry}");
            });
        }

        // Replaced record at the same numeric index after lookup must be rejected.
        rt.eval_module("import { value } from './other.mjs'; globalThis.other = value;", "load_other.mjs").expect("other");
        let err = rt.eval_module("import './replaced_slot.mjs';", "replaced_entry.mjs").err().expect("replaced slot must be rejected");
        assert!(matches!(err, j8::frame::Error::Exception));
        rt.enter(|a| {
            let _ = a.take_exception();
        });
    });
}

struct DepPlatform(DefaultPlatform);

impl j8::frame::Pool for DepPlatform {
    fn threads(&self) -> usize {
        self.0.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.0.run(jobs);
    }
}

impl j8::frame::Platform for DepPlatform {
    fn now(&self) -> std::time::Duration {
        self.0.now()
    }

    fn load_module(&self, scope: &mut j8::frame::Scope<'_, '_>, referrer: &str, specifier: &str) -> Result<(String, String), j8::frame::Error> {
        match specifier {
            "./dep.mjs" => Ok((String::from("dep.mjs"), String::from("export const x = 42;"))),
            _ => Err(scope.module_not_found(referrer, specifier)),
        }
    }

    fn print(&self, line: &str) {
        self.0.print(line);
    }
}

#[test]
fn module_body_loads_other_modules_and_reuses_import_meta_and_namespace() {
    let platform = SyncHost::platform(DepPlatform(DefaultPlatform::default()));
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = SyncHost::runtime(set, Executor::default()).expect("runtime");
        rt.eval_module(
            "
            import * as dep from './dep.mjs';
            const beforeMeta = import.meta.url;
            for (let i = 0; i < 8; i++) {
                reenter.syncRequire(`extra-${i}.mjs`, `export const v = ${i};`);
            }
            globalThis.out = `${beforeMeta}|${import.meta.url}|${dep.x}`;
            ",
            "entry.mjs",
        )
        .expect("entry module runs");
        let got = rt.eval("globalThis.out", "check.js").expect("check");
        assert_eq!(rt.text(&got), "entry.mjs|entry.mjs|42");
    });
}

#[test]
fn uint8array_base64_handles_shared_and_resized_backing() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let result = rt
            .eval(
                r"
            const shared = new Uint8Array(new SharedArrayBuffer(6));
            shared.fill(255);
            const view = shared.subarray(1, 5);
            const {read, written} = view.setFromBase64(' Zm9v YmFy');
            const encoded = view.subarray(0, written).toBase64();
            const resized = new ArrayBuffer(4, {maxByteLength: 8});
            const fixed = new Uint8Array(resized, 0, 4);
            let error;
            try {
                fixed.toBase64({get omitPadding() { resized.resize(1); return false; }});
            } catch (e) { error = e.name; }
            [read, written, shared.join(), encoded, error].join('|')
            ",
                "base64.js",
            )
            .expect("base64 methods run");
        assert_eq!(rt.text(&result), "5|3|255,102,111,111,255,255|Zm9v|TypeError");
    });
}

#[test]
fn direct_eval_inherits_constructor_and_method_context() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval(
            r#"
            function Ordinary(value = (eval)("new.target")) { return (() => eval("eval('new.target') === value && value"))() || undefined; }
            const home = {
                __proto__: { get value() { return this.n; }, set value(n) { this.n = n; }, add(n) { return this.n + n; } },
                read(source) { return eval(source); },
            };
            class Base {
                constructor(value) { this.value = value; this.nt = new.target; }
                static get nameFromBase() { return this.name; }
            }
            class Derived extends Base {
                #secret() { return 7; }
                valueFromField = eval("new.target === undefined");
                static label = eval("super.nameFromBase");
                constructor() {
                    let early;
                    try { eval("super.value"); } catch (e) { early = e.name; }
                    if (early !== "ReferenceError") throw new Error("uninitialized this");
                    const result = (() => eval("eval('super(35)')"))();
                    if (result !== this || this.nt !== Derived) throw new Error("wrong constructor context");
                    try { eval("super(0)"); } catch (e) { this.duplicate = e.name; }
                }
                get total() { return this.#secret() + this.value; }
            }
            class InDefault extends Base {
                constructor(instance = eval("super(5)")) {
                    if (instance !== this) throw new Error("wrong default parameter context");
                }
            }
            function* generator() { yield eval("new.target"); }
        "#,
            "eval-context.js",
        )
        .unwrap_or_else(|err| panic!("{err:?}: {}", rt.exception_text()));
        let result = rt
            .eval(
                r#"
            const d = new Derived();
            const receiver = {n: 0};
            home.read.call(receiver, "super.value = 40");
            [
                Ordinary() === undefined, new Ordinary() === Ordinary,
                home.read("(() => super['value'])()") === undefined,
                home.read.call(receiver, "super.add(2)"),
                home.read.call(receiver, "class Inner { [super.value]() {} }; new Inner()[40] !== undefined"),
                d.total, d.valueFromField, d.duplicate, Derived.label,
                new InDefault().value, generator().next().value === undefined,
            ].join("|")
        "#,
                "eval-context-check.js",
            )
            .unwrap_or_else(|err| panic!("{err:?}: {}", rt.exception_text()));
        assert_eq!(rt.text(&result), "true|true|true|42|true|42|true|ReferenceError|Derived|5|true");
    });
}

#[test]
fn direct_eval_context_stops_at_ordinary_and_indirect_calls() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let r = rt
            .eval(
                r#"
            const fails = fn => { try { fn(); return false; } catch (e) { return e instanceof SyntaxError; } };
            const top = () => eval("new.target");
            const obj = {
                method() {
                    return [
                        fails(() => eval?.("new.target")),
                        fails(() => (0, eval)("super.x")),
                        fails(() => eval("super()")),
                        fails(() => eval("function inner() { return super.x; }")),
                        fails(function () { return eval("super.x"); }),
                        function () { return eval("new.target"); }() === undefined,
                    ];
                },
            };
            [fails(top), ...obj.method()].every(Boolean)
        "#,
                "eval-context-errors.js",
            )
            .unwrap_or_else(|err| panic!("{err:?}: {}", rt.exception_text()));
        assert_eq!(rt.text(&r), "true");
    });
}

#[test]
fn direct_eval_cannot_redeclare_parameters_during_initialization() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval(
            r#"
            globalThis.results = [];
            const checks = [
                async (a = eval('var a = 42')) => a,
                async ({x} = {}, b = eval('function x() {}')) => b,
                async function(a = eval('var arguments')) { return a; },
                async (a = eval("eval('var a = 42')")) => a,
                async (a = eval('"use strict"; var a = 42; a')) => a,
                async (a = eval('let a = 42; a')) => a,
                async (a = (0, eval)('var j8IndirectA = 42; j8IndirectA')) => a,
                async (j8OptionalA = eval?.('var j8OptionalA = 42; j8OptionalA')) => j8OptionalA,
                async (a = eval('{ function a() {} } 42')) => a,
                async (a = 1) => { eval('var a = 42'); return a; },
            ];
            Promise.all(checks.map(f => f().catch(e => e.name))).then(values => { results = values; });
        "#,
            "eval-params.js",
        )
        .expect("script runs");
        rt.run_until_idle().expect("promises settle");
        let r = rt.eval("results.join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "SyntaxError|SyntaxError|SyntaxError|SyntaxError|42|42|42|42|42|42");
    });
}

#[test]
fn suspended_destructuring_closes_the_inner_iterator() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval(
            r"
            globalThis.results = [];
            async function check(closeResult, injectedThrow) {
                let closes = 0;
                let body = 0;
                const iterable = {
                    [Symbol.iterator]() {
                        return {
                            next() { return {done: false, value: undefined}; },
                            return() { closes++; return closeResult; },
                        };
                    },
                };
                async function *gen() {
                    for await ([{} = yield] of [iterable]) body++;
                }
                const iter = gen();
                const started = await iter.next();
                let completion;
                try {
                    const result = await (injectedThrow ? iter.throw('original') : iter.return(42));
                    completion = result.done + ':' + result.value;
                } catch (e) {
                    completion = e === 'original' ? e : e.name;
                }
                return [started.done, closes, body, completion].join(':');
            }
            Promise.all([check(null, false), check({}, false), check(null, true)]).then(values => { results = values; });
        ",
            "iterator-close.js",
        )
        .expect("script runs");
        rt.run_until_idle().expect("promises settle");
        let r = rt.eval("results.join('|')", "check.js").expect("script runs");
        assert_eq!(rt.text(&r), "false:1:0:TypeError|false:1:0:true:42|false:1:0:original");
    });
}

mod atomics_wait {
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use j8::builtins::Builtins;
    use j8::frame::{CreateParams, Isolate, Property, Source};
    use j8::{IntoJs, Shared, SharedMemory};
    use j8executor::Executor;
    use j8platform::DefaultPlatform;

    fn with_agent(shared: Shared, allow_atomics_wait: bool, test: impl FnOnce(&mut dyn FnMut(&str) -> String)) {
        let platform = DefaultPlatform::default();
        let mut isolate = Isolate::new(&platform, CreateParams { allow_atomics_wait, ..CreateParams::default() });
        let context = isolate.create_context(&Builtins);
        let executor = Executor::default();
        isolate.enter(&context, &executor, |a| {
            let shared = shared.into_js(a).unwrap();
            a.define(a.context.global, "shared", Property::data(shared)).unwrap();
        });
        test(&mut |text| {
            let value = executor.eval(&mut isolate, &context, &Source { text, file: "agent.js" }).unwrap();
            isolate.enter(&context, &executor, |a| {
                let value = a.local(&value);
                a.to_string(value).unwrap().to_string()
            })
        });
    }

    /// For what comes at once, on a full machine too: only a test that fails takes this long.
    const PATIENCE: Duration = Duration::from_secs(30);

    #[test]
    fn notify_across_agents_uses_the_shared_backing_and_byte_offset() {
        let shared = Shared(SharedMemory::new(32, None).unwrap());
        let other = Shared(SharedMemory::new(32, None).unwrap());
        let (waiting, start) = mpsc::channel();
        thread::scope(|scope| {
            let backing = shared.clone();
            let worker = scope.spawn(move || {
                with_agent(backing, true, |eval| {
                    assert_eq!(eval("Atomics.store(new Int32Array(shared, 8), 0, 17)"), "17");
                    waiting.send(()).unwrap();
                    assert_eq!(eval("Atomics.wait(new BigInt64Array(shared, 8), 0, 17n, 60000)"), "ok");
                });
            });
            start.recv_timeout(PATIENCE).unwrap();
            with_agent(other, false, |eval| assert_eq!(eval("Atomics.notify(new Int32Array(shared), 2)"), "0"));
            with_agent(shared, false, |eval| {
                assert_eq!(eval("Atomics.notify(new Int32Array(shared), 1)"), "0");
                assert_eq!(eval("Atomics.notify(new Int32Array(shared), 2, -3)"), "0");
                let deadline = Instant::now() + PATIENCE;
                loop {
                    let count = eval("Atomics.notify(new Int32Array(shared), 2, 1.9)");
                    if count == "1" {
                        break;
                    }
                    assert_eq!(count, "0");
                    assert!(Instant::now() < deadline, "the other isolate never joined the waiter list");
                    thread::sleep(Duration::from_millis(1));
                }
                assert_eq!(eval("Atomics.notify(new Int32Array(shared), 2)"), "0");
            });
            worker.join().unwrap();
        });
    }

    #[test]
    fn wait_checks_agent_permission_after_coercions() {
        let shared = Shared(SharedMemory::new(16, None).unwrap());
        with_agent(shared, false, |eval| {
            assert_eq!(
                eval(
                    r"{
                const ta = new Int32Array(shared);
                const order = [];
                const item = (name, value) => ({valueOf() {order.push(name); return value;}});
                try { Atomics.wait(ta, item('index', 0), item('value', 1), item('timeout', 0)); }
                catch (e) { [e.name, ...order].join(','); }
            }"
                ),
                "TypeError,index,value,timeout"
            );
            assert_eq!(
                eval(
                    r"try {
                Atomics.wait(new Int32Array(1), {valueOf() { throw new Error('index'); }}, 0, 0);
            } catch (e) { e.name; }"
                ),
                "TypeError"
            );
            assert_eq!(
                eval(
                    r"try {
                Atomics.notify(new Int32Array(1), 1, {valueOf() { throw new Error('count'); }});
            } catch (e) { e.name; }"
                ),
                "RangeError"
            );
            assert_eq!(
                eval(
                    r"try {
                Atomics.notify(new Int32Array(1), 0, {valueOf() { throw new SyntaxError('count'); }});
            } catch (e) { e.name; }"
                ),
                "SyntaxError"
            );
            assert_eq!(eval("Atomics.notify(new BigInt64Array(1), 0, Infinity)"), "0");
        });
    }

    #[test]
    fn real_timeout_removes_the_waiter_and_does_not_change_memory() {
        let shared = Shared(SharedMemory::new(8, None).unwrap());
        with_agent(shared, true, |eval| {
            assert_eq!(eval("Atomics.wait(new Int32Array(shared), 0, 1, -Infinity)"), "not-equal");
            assert_eq!(eval("Atomics.wait(new Int32Array(shared), 0, 4294967296, 0)"), "timed-out");
            assert_eq!(eval("Atomics.wait(new BigInt64Array(shared), 0, 18446744073709551616n, 0)"), "timed-out");
            let start = Instant::now();
            assert_eq!(eval("Atomics.wait(new Int32Array(shared), 0, 0, 25)"), "timed-out");
            assert!(start.elapsed() >= Duration::from_millis(25));
            assert_eq!(eval("Atomics.notify(new BigInt64Array(shared), 0)"), "0");
            assert_eq!(eval("Atomics.load(new BigInt64Array(shared), 0)"), "0");
        });
    }
}

/// What a native call starts goes on without another script to push it: a dynamic import, promise reactions and rejections.
#[test]
fn a_native_call_leaves_no_job_behind() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let read = |text: &str| {
            rt.enter(|a| {
                let v = a.get_named(j8::frame::Value::Object(a.context.global), text).expect("a global");
                String::from(&**a.to_string(v).expect("text"))
            })
        };
        rt.eval("globalThis.log = ''; globalThis.start = (what) => { import(what).then((ns) => { log += ns.add(1, 2) }, (e) => { log += e.name }); log += 'started '; }", "setup.js").expect("setup");
        rt.enter(|a| {
            let start = a.get_named(j8::frame::Value::Object(a.context.global), "start").expect("defined");
            let natives = j8::Glue::natives(a);
            natives.define(a.mc, "start", j8::frame::Property::data(start));
        });
        rt.call_native("start", "demo:calc".to_owned()).expect("starts");
        assert_eq!(read("log"), "started 3", "the import has settled when the call returns");
        rt.call_native("start", "./missing.mjs".to_owned()).expect("starts");
        assert_eq!(read("log"), "started 3started TypeError");
        assert!(rt.call_native("absent", 1.0).is_err());
        rt.run_until_idle().expect("nothing to do");
        // Code a host runs inside `enter` leaves its jobs to the loop
        rt.enter(|a| {
            let start = a.get_named(j8::frame::Value::Object(a.context.global), "start").expect("defined");
            let what = a.string("demo:calc").into();
            a.call(start, j8::frame::Value::Undefined, &[what]).expect("runs");
        });
        rt.run_until_idle().expect("settles");
        assert_eq!(read("log"), "started 3started TypeErrorstarted 3");
    });
}

/// A native call while a script is paused between two slices: its reactions wait for that script to end.
#[test]
fn jobs_of_a_native_call_do_not_run_inside_a_paused_script() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval(
            "globalThis.log = ''; globalThis.running = false; globalThis.go = true; globalThis.start = () => { go = false; log += running; Promise.resolve().then(() => { log += '|' + running }) }",
            "setup.js",
        )
        .expect("setup");
        std::thread::scope(|s| {
            let script = s.spawn(|| rt.eval("running = true; for (let i = 0; go && i < 1e9; i++) {} for (let i = 0; i < 1e6; i++) {} running = false", "long.js").map(drop));
            while !rt.enter(|a| {
                let on = a.get_named(j8::frame::Value::Object(a.context.global), "running").expect("defined");
                let on = a.to_boolean(on);
                if on {
                    let start = a.get_named(j8::frame::Value::Object(a.context.global), "start").expect("defined");
                    a.call(start, j8::frame::Value::Undefined, &[]).expect("runs");
                }
                on
            }) {}
            script.join().expect("no panic").expect("the script runs");
        });
        rt.run_until_idle().expect("settles");
        let r = rt.eval("log", "check.js").expect("runs");
        assert_eq!(rt.text(&r), "true|false");
    });
}

/// Every way into JavaScript, each running `BODY`.
#[derive(Clone, Copy, Debug)]
enum Way {
    Eval,
    Module,
    StaticImport,
    AfterAwait,
    DynamicImport,
    ImportFromNative,
    Native,
    Entry,
    Reaction,
}

impl Way {
    const ALL: [Self; 9] = [Self::Eval, Self::Module, Self::StaticImport, Self::AfterAwait, Self::DynamicImport, Self::ImportFromNative, Self::Native, Self::Entry, Self::Reaction];

    fn go(self, rt: &j8::Runtime<'_>, dir: &std::path::Path, body: &str) -> Result<(), j8::frame::Error> {
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).expect("a file");
            path.to_str().expect("a path").to_owned()
        };
        let body_file = file("body.mjs", body);
        let main = dir.join("main.mjs").to_str().expect("a path").to_owned();
        match self {
            Self::Eval => rt.eval(&format!("{{ {body} }}"), "main.js"),
            Self::Module => rt.eval_module(body, &main),
            Self::StaticImport => rt.eval_module("import './body.mjs'", &main),
            Self::AfterAwait => {
                file("waits.mjs", "await null;");
                file("after.mjs", &format!("import './waits.mjs'; {body}"));
                rt.eval_module("import './after.mjs'", &main)
            }
            Self::DynamicImport => rt.eval(&format!("import({body_file:?}).catch((e) => {{ failure = String(e) }})"), "main.js"),
            Self::ImportFromNative => rt.call_native("load", body_file),
            Self::Native => rt.call_native("body", 0.0),
            Self::Entry => rt.boot_module(&format!("export default function () {{ {body} }}"), "entry.mjs"),
            Self::Reaction => rt.eval(&format!("Promise.resolve().then(() => {{ {body} }})"), "main.js"),
        }
        .map(drop)
    }

    fn run<R>(self, name: &str, body: &str, f: impl FnOnce(&j8::Runtime<'_>, &dyn Fn() -> Result<(), j8::frame::Error>) -> R) -> R {
        let dir = std::env::temp_dir().join(format!("j8-ways-{name}-{self:?}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        let platform = Child::platform(DefaultPlatform::default());
        let r = j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
            let rt = Child::runtime(set, Executor::default()).expect("runtime");
            let setup = format!(
                "globalThis.failure = ''; globalThis.running = false; globalThis.go = false; globalThis.seen = ''; globalThis.load = (what) => {{ import(what).catch((e) => {{ failure = String(e) }}) }}; globalThis.body = () => {{ {body} }};"
            );
            rt.eval(&setup, "setup.js").expect("setup");
            rt.enter(|a| {
                let natives = j8::Glue::natives(a);
                for name in ["load", "body"] {
                    let f = a.get_named(j8::frame::Value::Object(a.context.global), name).expect("defined");
                    natives.define(a.mc, name, j8::frame::Property::data(f));
                }
            });
            f(&rt, &|| self.go(&rt, &dir, body))
        });
        let _ = std::fs::remove_dir_all(&dir);
        r
    }

    fn read(rt: &j8::Runtime<'_>, name: &str) -> String {
        rt.enter(|a| {
            let v = a.get_named(j8::frame::Value::Object(a.context.global), name).expect("a global");
            String::from(&**a.to_string(v).expect("text"))
        })
    }

    fn wait_until_running(rt: &j8::Runtime<'_>) {
        let start = std::time::Instant::now();
        while Self::read(rt, "running") != "true" {
            assert!(start.elapsed() < std::time::Duration::from_secs(10), "the code never ran");
        }
    }
}

#[test]
fn whatever_way_code_is_entered_it_gives_way_to_others() {
    for way in Way::ALL {
        let body = "globalThis.running = true; const end = Date.now() + 4000; while (!globalThis.go && Date.now() < end) {} globalThis.seen = globalThis.go;";
        way.run("slices", body, |rt, go| {
            std::thread::scope(|s| {
                s.spawn(|| {
                    Way::wait_until_running(rt);
                    rt.enter(|a| {
                        let global = a.context.global;
                        global.define(a.mc, "go", j8::frame::Property::data(true.into()));
                    });
                });
                go().unwrap_or_else(|e| panic!("{way:?}: {e:?} {}", rt.exception_text()));
            });
            assert_eq!((Way::read(rt, "seen"), Way::read(rt, "failure")), ("true".to_owned(), String::new()), "{way:?} let nobody in while it ran");
        });
    }
}

#[test]
fn whatever_way_code_is_entered_its_microtasks_have_run_on_return() {
    for way in Way::ALL {
        let body = "globalThis.seen += 'a'; Promise.resolve().then(() => { globalThis.seen += 'b' }).then(() => { globalThis.seen += 'c' });";
        way.run("jobs", body, |rt, go| {
            go().unwrap_or_else(|e| panic!("{way:?}: {e:?} {}", rt.exception_text()));
            assert_eq!((Way::read(rt, "seen"), Way::read(rt, "failure")), ("abc".to_owned(), String::new()), "{way:?}");
        });
        // Code that throws leaves none behind either
        way.run("throws", &format!("{body} throw new Error('thrown');"), |rt, go| {
            let r = go();
            let failure = Way::read(rt, "failure");
            match way {
                Way::DynamicImport | Way::ImportFromNative => assert!(r.is_ok() && failure == "Error: thrown", "{way:?}: {r:?} {failure}"),
                Way::Reaction => assert!(r.is_ok(), "{way:?}: {r:?}"),
                _ => {
                    assert!(matches!(r, Err(j8::frame::Error::Exception)), "{way:?}: {r:?}");
                    assert!(rt.exception_text().contains("Error: thrown"), "{way:?}: {}", rt.exception_text());
                }
            }
            assert_eq!(Way::read(rt, "seen"), "abc", "{way:?}");
        });
    }
}

#[test]
fn on_with_runs_setup_between_the_natives_and_the_preludes() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = j8::Runtime::on_with::<Child>(set, Executor::default(), |a| {
            let natives = j8::Glue::natives(a);
            let seen = a.get_named(natives.into(), "greeter").is_ok_and(|g| g != j8::frame::Value::Undefined);
            a.context.global.define(a.mc, "setupSawNatives", j8::frame::Property::data(seen.into()));
        })
        .expect("runtime");
        let answer = rt.eval("[setupSawNatives, layers.join()].join('|')", "setup.js").unwrap();
        assert_eq!(rt.text(&answer), "true|base,child,function,true");
    });
}

#[test]
fn handle_terminates_a_runaway_runtime() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        let handle = rt.handle();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            handle.terminate();
        });
        assert!(matches!(rt.eval("for (;;) {}", "loop.js"), Err(j8::frame::Error::Terminated)));
        stop.join().unwrap();
    });
}

#[derive(Default)]
struct Tracking {
    inner: DefaultPlatform,
    events: std::sync::Mutex<Vec<&'static str>>,
}

impl j8::frame::Pool for Tracking {
    fn threads(&self) -> usize {
        self.inner.threads()
    }

    fn run(&self, jobs: Vec<j8::frame::Task<'_>>) {
        self.inner.run(jobs);
    }
}

impl j8::frame::Platform for Tracking {
    fn now(&self) -> std::time::Duration {
        self.inner.now()
    }

    fn print(&self, line: &str) {
        self.inner.print(line);
    }

    fn unhandled_rejection<'scope>(&self, _: &mut j8::frame::Scope<'scope, '_>, _: j8::frame::JsObject<'scope>, _: j8::frame::Value<'scope>) {
        self.events.lock().unwrap().push("unhandled");
    }

    fn rejection_handled<'scope>(&self, _: &mut j8::frame::Scope<'scope, '_>, _: j8::frame::JsObject<'scope>) {
        self.events.lock().unwrap().push("handled");
    }
}

#[test]
fn rejection_handled_follows_a_late_handler() {
    let platform = Base::platform(Tracking::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).expect("runtime");
        rt.eval("globalThis.late = Promise.reject(new Error('late'))", "reject.js").unwrap();
        rt.run_until_idle().unwrap();
        rt.eval("late.catch(() => {})", "catch.js").unwrap();
        rt.run_until_idle().unwrap();
        rt.eval("Promise.reject(1).catch(() => {})", "early.js").unwrap();
        rt.run_until_idle().unwrap();
    });
    assert_eq!(*platform.inner().events.lock().unwrap(), ["unhandled", "handled", "handled"]);
}

#[test]
fn busy_counts_the_wall_time_each_runtime_runs_and_reads_from_any_thread() {
    let platform = Base::platform(DefaultPlatform::default());
    let threads = std::num::NonZeroUsize::new(2).unwrap();
    j8::EventLoopSet::scope(&platform, threads, |set| {
        let busy = Base::runtime(set, Executor::default()).unwrap();
        let idle = Base::runtime(set, Executor::default()).unwrap();
        let (busy_before, idle_before) = (busy.busy(), idle.busy());
        let done = std::sync::atomic::AtomicBool::new(false);
        let seen = std::thread::scope(|s| {
            let reader = s.spawn(|| {
                let mut seen = Vec::new();
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    seen.push(busy.busy());
                    std::thread::yield_now();
                }
                seen
            });
            busy.eval("let sum = 0; for (let i = 0; i < 2e7; i++) sum += i % 7; sum", "busy.js").unwrap();
            idle.eval("1", "idle.js").unwrap();
            done.store(true, std::sync::atomic::Ordering::Release);
            reader.join().unwrap()
        });
        assert_ne!(seen, [] as [std::time::Duration; 0]);
        assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]));
        let spent = busy.busy().saturating_sub(busy_before);
        let rested = idle.busy().saturating_sub(idle_before);
        assert!(spent >= std::time::Duration::from_millis(20), "busy for {spent:?}");
        assert!(rested * 10 <= spent, "idle for {rested:?} against {spent:?}");
    });
}

/// What a thread's CPU clock may read over the wall time of the slices it ran in: a tick of the clock, and on Windows a share of that wall time,
/// since the clock there is the thread's cycle count over a rate of the time stamp counter measured once, not counted in nanoseconds.
const CPU_TICK: std::time::Duration = std::time::Duration::from_millis(1);
const CPU_SHARE: f64 = if cfg!(windows) { 0.05 } else { 0.0 };

fn cpu_within(cpu: std::time::Duration, wall: std::time::Duration, ticks: u32) -> bool {
    cpu <= wall + wall.mul_f64(CPU_SHARE) + CPU_TICK * ticks
}

#[test]
fn a_busy_reader_tells_the_cpu_time_of_a_runtime_and_of_its_unfinished_task_from_any_thread() {
    let platform = Base::platform(DefaultPlatform::default());
    let threads = std::num::NonZeroUsize::new(2).unwrap();
    j8::EventLoopSet::scope(&platform, threads, |set| {
        let busy = Base::runtime(set, Executor::default()).unwrap();
        let idle = Base::runtime(set, Executor::default()).unwrap();
        let (reader, resting) = (busy.busy_reader(), idle.busy_reader());
        let done = std::sync::atomic::AtomicBool::new(false);
        let (turns, totals) = std::thread::scope(|s| {
            let watcher = s.spawn(|| {
                let (mut turns, mut totals) = (Vec::new(), Vec::new());
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    turns.push(reader.turn());
                    totals.push(reader.total());
                    std::thread::yield_now();
                }
                (turns, totals)
            });
            busy.eval("let sum = 0; for (let i = 0; i < 2e7; i++) sum += i % 7; sum", "busy.js").unwrap();
            idle.eval("1", "idle.js").unwrap();
            done.store(true, std::sync::atomic::Ordering::Release);
            watcher.join().unwrap()
        });
        assert!(totals.windows(2).all(|pair| pair[0] <= pair[1]), "the total only grows");
        let longest = turns.iter().max().copied().unwrap_or_default();
        assert!(longest >= std::time::Duration::from_millis(5), "the long task was seen while it ran: {longest:?}");
        assert_eq!(reader.turn(), std::time::Duration::ZERO, "a finished task is no turn any more");
        let (spent, rested) = (reader.total(), resting.total());
        assert!(spent >= std::time::Duration::from_millis(20), "ran for {spent:?}");
        assert!(rested <= spent / 4 + CPU_TICK, "idle for {rested:?} against {spent:?}");
        assert!(cpu_within(spent, busy.busy(), 4), "each slice's CPU time is read inside its wall time, so it is no more: {spent:?} against {:?}", busy.busy());
        for _ in 0..20 {
            busy.eval("{ let n = 0; for (let i = 0; i < 2e5; i++) n += i; n }", "short.js").unwrap();
            assert_eq!(reader.turn(), std::time::Duration::ZERO, "each short task starts its turn again");
        }
        assert!(reader.total() > spent, "and adds to the total");
    });
}

#[test]
fn an_unsliced_task_reads_no_more_cpu_time_than_its_one_slice_of_wall_time_and_a_tick() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let reader = rt.busy_reader();
        let (cpu, wall) = (reader.total(), rt.busy());
        let spun = rt.submit_enter(|a| {
            let start = std::time::Instant::now();
            let mut n = 0u64;
            while start.elapsed() < std::time::Duration::from_millis(200) {
                n = std::hint::black_box(n.wrapping_add(1));
            }
            j8::IntoJs::into_js("spun", a)
        });
        spun.take().unwrap();
        let (spent, took) = (reader.total().saturating_sub(cpu), rt.busy().saturating_sub(wall));
        assert!(spent > std::time::Duration::ZERO, "the closure ran on the loop's thread: {spent:?}");
        assert!(cpu_within(spent, took, 1), "a closure runs in one slice, so its CPU time is within that slice's wall time: {spent:?} against {took:?}");
    });
}

#[test]
fn a_busy_reader_counts_the_wall_time_of_a_slice_while_it_runs_and_then_what_busy_counts() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let reader = rt.busy_reader();
        let before = reader.wall();
        assert_eq!(before, rt.busy(), "between slices the wall time is what busy() counts");
        let done = std::sync::atomic::AtomicBool::new(false);
        let walls = std::thread::scope(|s| {
            let watcher = s.spawn(|| {
                let mut walls = Vec::new();
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    walls.push(reader.wall());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                walls
            });
            let spun = rt.submit_enter(|a| {
                let start = std::time::Instant::now();
                let mut n = 0u64;
                while start.elapsed() < std::time::Duration::from_millis(300) {
                    n = std::hint::black_box(n.wrapping_add(1));
                }
                j8::IntoJs::into_js("spun", a)
            });
            spun.take().unwrap();
            done.store(true, std::sync::atomic::Ordering::Release);
            watcher.join().unwrap()
        });
        let after = reader.wall();
        assert_eq!(after, rt.busy(), "once the slice is over, wall() is busy()");
        assert!(walls.windows(2).all(|pair| pair[0] <= pair[1]), "the wall time only grows");
        let (low, high) = (before + std::time::Duration::from_millis(50), after.saturating_sub(std::time::Duration::from_millis(50)));
        assert!(walls.iter().any(|wall| (low..=high).contains(wall)), "the slice was counted while it ran: {before:?} .. {after:?}, read {walls:?}");
        assert!(cpu_within(reader.total(), after, 4), "the CPU time stays within the wall time");
    });
}

#[test]
fn an_async_task_that_never_settles_but_yields_between_pieces_of_work_starts_its_turn_again_each_time() {
    let platform = Base::platform(DefaultPlatform::default());
    let threads = std::num::NonZeroUsize::new(2).unwrap();
    j8::EventLoopSet::scope(&platform, threads, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let reader = rt.busy_reader();
        let serve = "globalThis.wake = null; globalThis.served = 0;
            (async () => { for (;;) { let n = 0; for (let i = 0; i < 1e6; i++) n += i % 3; served++; await new Promise((r) => { wake = r; }); } })();
            'serving'";
        assert_eq!(rt.text(&rt.eval(serve, "serve.js").unwrap()), "serving");
        let before = reader.total();
        let done = std::sync::atomic::AtomicBool::new(false);
        let turns = std::thread::scope(|s| {
            let watcher = s.spawn(|| {
                let mut turns = Vec::new();
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    turns.push(reader.turn());
                    std::thread::yield_now();
                }
                turns
            });
            for _ in 0..30 {
                rt.eval("wake(); served", "wake.js").unwrap();
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            done.store(true, std::sync::atomic::Ordering::Release);
            watcher.join().unwrap()
        });
        assert_eq!(rt.text(&rt.eval("served", "served.js").unwrap()), "31", "the task served every wake and still has not settled");
        let spent = reader.total().saturating_sub(before);
        let longest = turns.iter().max().copied().unwrap_or_default();
        assert!(spent > std::time::Duration::ZERO, "the pieces of work ran");
        assert!(longest * 3 <= spent, "each piece is a turn of its own, not one that grows across the awaits (a CPU clock may tick by {CPU_TICK:?}): {longest:?} against {spent:?}");
        assert_eq!(reader.turn(), std::time::Duration::ZERO, "back at the event loop, no turn is running");
    });
}

fn note(a: &mut j8::frame::Scope<'_, '_>, what: &str) -> Result<(), j8::frame::Error> {
    let global = a.context.global.into();
    let note = a.get_named(global, "note")?;
    let what = j8::IntoJs::into_js(what, a)?;
    a.call(note, j8::frame::Value::Undefined, &[what]).map(drop)
}

#[test]
fn submitted_enters_run_in_order_with_the_runtime_own_tasks() {
    let platform = Base::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Base::runtime(set, Executor::default()).unwrap();
        let setup = "globalThis.log = []; globalThis.note = (what) => log.push(what);
            globalThis.later = (what) => Promise.resolve().then(() => note(what));
            Promise.resolve().then(() => note('micro'));";
        rt.eval(setup, "order.js").unwrap();
        let mut first = rt.submit_enter(|a| {
            note(a, "a")?;
            let global = a.context.global.into();
            let later = a.get_named(global, "later")?;
            let what = j8::IntoJs::into_js("a micro", a)?;
            a.call(later, j8::frame::Value::Undefined, &[what])?;
            j8::IntoJs::into_js("first", a)
        });
        let second = rt.submit_enter(|a| {
            note(a, "b")?;
            j8::IntoJs::into_js("second", a)
        });
        let first = loop {
            if let Some(done) = first.try_take() {
                break done.unwrap();
            }
            std::thread::yield_now();
        };
        let second = second.take().unwrap();
        assert_eq!((rt.text(&first), rt.text(&second)), (String::from("first"), String::from("second")));
        let log = rt.eval("log.join()", "log.js").unwrap();
        assert_eq!(rt.text(&log), "micro,a,a micro,b");
        let failed = rt.submit_enter(|a| Err(a.throw(j8::frame::ErrorKind::Type, "refused")));
        assert!(matches!(failed.take(), Err(j8::frame::Error::Exception)));
        assert!(rt.exception_text().contains("refused"));
    });
}

#[test]
fn one_thread_drives_many_runtimes_by_submitting_and_polling() {
    const RUNTIMES: usize = 3;
    const ROUNDS: usize = 10;
    let platform = Base::platform(DefaultPlatform::default());
    let threads = std::num::NonZeroUsize::new(2).unwrap();
    j8::EventLoopSet::scope(&platform, threads, |set| {
        let runtimes: Vec<_> = (0..RUNTIMES).map(|_| Base::runtime(set, Executor::default()).unwrap()).collect();
        for round in 0..ROUNDS {
            let mut pending: Vec<_> = runtimes
                .iter()
                .enumerate()
                .map(|(i, rt)| {
                    let n = f64::from(u32::try_from(round * 10 + i).unwrap());
                    (i, rt.submit_enter(move |a| j8::IntoJs::into_js(n, a)))
                })
                .collect();
            let mut answers = vec![String::new(); RUNTIMES];
            while !pending.is_empty() {
                pending.retain_mut(|(i, ticket)| match ticket.try_take() {
                    Some(done) => {
                        answers[*i] = runtimes[*i].text(&done.unwrap());
                        false
                    }
                    None => true,
                });
                std::thread::yield_now();
            }
            let expected: Vec<String> = (0..RUNTIMES).map(|i| (round * 10 + i).to_string()).collect();
            assert_eq!(answers, expected);
        }
    });
}

/// Polls `ticket` until it is answered and reads the answer as text.
fn answered<'p>(rt: &j8::Runtime<'p>, mut ticket: j8::Ticket<'p>) -> Result<String, j8::frame::Error> {
    loop {
        if let Some(answer) = ticket.try_take() {
            return answer.map(|g| rt.text(&g));
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn runtime_submissions_answer_on_their_tickets_in_order() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        rt.eval("globalThis.note = (x) => { log += x; return x; }", "setup.js").expect("setup");
        rt.enter(|a| {
            let note = a.get_named(j8::frame::Value::Object(a.context.global), "note").expect("defined");
            let natives = j8::Glue::natives(a);
            natives.define(a.mc, "note", j8::frame::Property::data(note));
        });
        let script = rt.submit("log = 's'", "script.js");
        let module = rt.submit_module("log += 'm';", "module.mjs");
        let native = rt.submit_native("note", "n".to_owned());
        let call = rt.submit_call(|a| Ok((a.get_named(j8::frame::Value::Object(a.context.global), "String")?, vec![a.string("c").into()])));
        let boot = rt.submit_boot_module("export default function () { log += 'b'; return log; }", "boot.mjs");
        let absent = rt.submit_native("absent", 1.0);
        answered(&rt, script).expect("the script runs");
        answered(&rt, module).expect("the module runs");
        assert_eq!(answered(&rt, native).expect("the native call runs"), "n");
        assert_eq!(answered(&rt, call).expect("the call runs"), "c");
        answered(&rt, boot).expect("the entry module runs");
        assert!(answered(&rt, absent).is_err(), "a missing native is the ticket's error");
        let log = rt.eval("log", "log.js").expect("the log");
        assert_eq!(rt.text(&log), "smnb");
    });
}

#[test]
fn a_runtime_handle_terminates_and_exits_the_runtime() {
    let platform = Child::platform(DefaultPlatform::default());
    j8::EventLoopSet::scope(&platform, std::num::NonZeroUsize::MIN, |set| {
        let rt = Child::runtime(set, Executor::default()).expect("runtime");
        let handle = rt.handle();
        let spin = rt.submit("for (;;) {}", "spin.js");
        handle.terminate();
        assert!(matches!(answered(&rt, spin), Err(j8::frame::Error::Terminated)), "a termination ends the running script");
        assert_eq!(answered(&rt, rt.submit("1 + 1", "after.js")).expect("the runtime stays usable"), "2");
        let spin = rt.submit("for (;;) {}", "spin.js");
        let queued = rt.submit("1 + 1", "queued.js");
        handle.exit();
        assert!(matches!(answered(&rt, spin), Err(j8::frame::Error::Terminated)), "an exit ends the running script");
        assert!(matches!(answered(&rt, queued), Err(j8::frame::Error::Terminated)), "and what was queued behind it");
        assert!(handle.has_exited());
    });
}
