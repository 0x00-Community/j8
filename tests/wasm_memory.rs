use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{ScriptKind, Source};
use j8platform::DefaultPlatform;

fn wasm(wat: &str) -> String {
    let buf = wast::parser::ParseBuffer::new(wat).expect("lexes");
    let mut module = wast::parser::parse::<wast::Wat>(&buf).expect("parses");
    let bytes = module.encode().expect("encodes");
    format!("new Uint8Array([{}])", bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(","))
}

fn eval(text: &str) -> Vec<String> {
    let platform = DefaultPlatform::default();
    [false, true]
        .into_iter()
        .map(|jit| {
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let executor = if jit { Executor::default().with_tier(j8jit::Jit::from(0)) } else { Executor::default() };
                let js = set.spawn(executor, &WebAssembly::from(Builtins));
                let v = js.eval(&Source { text, file: "memory.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("jit {jit}: {e:?}"));
                js.enter(|a| {
                    let v = a.local(&v);
                    String::from(&**a.to_string(v).expect("ToString"))
                })
            })
        })
        .collect()
}

fn throws(expr: &str) -> String {
    format!("(() => {{ try {{ {expr}; return 'no error' }} catch (e) {{ return e.constructor.name }} }})()")
}

fn both(text: &str, want: &str) {
    for (tier, got) in ["interpreted", "compiled"].into_iter().zip(eval(text)) {
        assert_eq!(got, want, "{tier}: {text}");
    }
}

#[test]
fn a_memory_too_large_to_allocate_is_a_range_error() {
    both(&throws("new WebAssembly.Memory({ initial: 2n ** 36n, address: 'i64' })"), "RangeError");
    both(&throws("new WebAssembly.Memory({ initial: 2n ** 36n, maximum: 2n ** 37n - 1n, address: 'i64' })"), "RangeError");
}

#[test]
fn a_memory64_past_16_gib_is_a_range_error() {
    both(&throws("new WebAssembly.Memory({ initial: 262_145n, address: 'i64' })"), "RangeError");
    both("new WebAssembly.Memory({ initial: 1n, maximum: 2n ** 37n - 1n, address: 'i64' }).buffer.byteLength", "65536");
}

#[test]
fn growing_past_the_limit_fails() {
    both(&throws("new WebAssembly.Memory({ initial: 1n, address: 'i64' }).grow(262_144n)"), "RangeError");
    both(&throws("new WebAssembly.Memory({ initial: 1n, address: 'i64' }).grow(2n ** 48n)"), "RangeError");
    both(&throws("new WebAssembly.Memory({ initial: 1 }).grow(65_536)"), "RangeError");
}

#[test]
fn memory_grow_past_the_limit_returns_minus_one() {
    let module = wasm(
        r#"(module
            (memory (export "m") i64 1)
            (func (export "grow") (param i64) (result i64) (memory.grow (local.get 0)))
            (func (export "size") (result i64) (memory.size)))"#,
    );
    let text = format!("const {{ grow, size }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; [grow(2n ** 36n), grow(262_144n), grow(2n ** 63n), grow(1n), size()].join()");
    both(&text, "-1,-1,-1,1,2");
}

#[test]
fn atomic_operators_work_on_a_memory_of_ones_own() {
    let module = wasm(
        r#"(module
            (memory (export "m") 1)
            (func (export "add") (param i32 i32) (result i32) (i32.atomic.rmw.add offset=4 (local.get 0) (local.get 1)))
            (func (export "swap") (param i32 i32 i32) (result i32) (i32.atomic.rmw8.cmpxchg_u (local.get 0) (local.get 1) (local.get 2)))
            (func (export "load") (param i32) (result i32) (atomic.fence) (i32.atomic.load (local.get 0)))
            (func (export "notify") (result i32) (memory.atomic.notify (i32.const 0) (i32.const 1)))
            (func (export "wait") (result i32) (memory.atomic.wait32 (i32.const 0) (i32.const 0) (i64.const 0))))"#,
    );
    let text = format!(
        "const {{ add, swap, load, notify, wait }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; \
         const trap = (f, ...a) => {{ try {{ return f(...a) }} catch (e) {{ return e.constructor === WebAssembly.RuntimeError && e.message }} }}; \
         [add(0, 7), add(0, -9), load(4), swap(4, 0x1fe, 5), swap(4, 1, 6), load(4), notify(), trap(load, 2), trap(load, 65536), trap(wait)].join()"
    );
    both(&text, "0,7,-2,254,5,-251,0,unaligned atomic,out of bounds memory access,expected shared memory");
}

#[test]
fn a_shared_memory_has_a_shared_buffer_that_keeps_its_length() {
    let module = wasm(
        r#"(module (memory (export "memory") 1 3 shared) (func (export "load") (param i32) (result i32) (i32.load (local.get 0))) (func (export "grow") (result i32) (memory.grow (i32.const 1))))"#,
    );
    let text = format!(
        "const {{ memory, load, grow }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports; const first = memory.buffer, out = []; \
         out.push(first instanceof SharedArrayBuffer, Object.isFrozen(first), first.growable, first === memory.buffer, first.byteLength); \
         new Int32Array(first)[3] = 7; out.push(load(12), memory.grow(1), first.byteLength, memory.buffer.byteLength, memory.buffer === first); \
         const second = memory.buffer; new Int32Array(second)[16384] = 9; out.push(load(65536), new Int32Array(second)[3]); \
         new Int32Array(first)[3] = 8; out.push(Atomics.load(new Int32Array(second), 3), grow(), grow(), memory.buffer.byteLength, second.byteLength); \
         try {{ memory.grow(1) }} catch (e) {{ out.push(e.name) }} out.join()"
    );
    both(&text, "true,true,false,true,65536,7,1,65536,131072,false,9,7,8,2,-1,196608,131072,RangeError");
}

#[test]
fn a_memory_is_imported_as_shared_or_not() {
    let (shared, own) = (wasm(r#"(module (import "a" "b" (memory 1 2 shared)))"#), wasm(r#"(module (import "a" "b" (memory 1 2)))"#));
    for (module, shared, want) in [(&shared, "true", "no error"), (&own, "false", "no error"), (&shared, "false", "LinkError"), (&own, "true", "LinkError")] {
        both(&throws(&format!("new WebAssembly.Instance(new WebAssembly.Module({module}), {{ a: {{ b: new WebAssembly.Memory({{ initial: 1, maximum: 2, shared: {shared} }}) }} }})")), want);
    }
    both(&throws("new WebAssembly.Memory({ initial: 1, shared: true })"), "TypeError");
    both(&format!("WebAssembly.validate({})", wasm("(module (memory 1 1 shared))")), "true");
}

/// Data of programs lies at fixed addresses, most of them further away than an instruction holds.
#[test]
fn accesses_far_from_their_index_are_checked_and_reach_their_place() {
    for (ty, far, index) in [("", 4_294_967_292_u64, "Number"), ("i64", 1 << 40, "BigInt")] {
        let t = if ty.is_empty() { "i32" } else { ty };
        let module = wasm(&format!(
            r#"(module
            (memory (export "m") {ty} 4)
            (func (export "put") (param {t} i32) (i32.store offset=100000 (local.get 0) (local.get 1)))
            (func (export "get") (param {t}) (result i32) (i32.load offset=100000 (local.get 0)))
            (func (export "byte") (param {t}) (result i32) (i32.load8_s offset=100003 (local.get 0)))
            (func (export "real") (param {t} f64) (result f64) (f64.store offset=70000 (local.get 0) (local.get 1)) (f64.load offset=70000 (local.get 0)))
            (func (export "far") (param {t}) (result i32) (i32.load offset={far} (local.get 0))))"#
        ));
        let text = format!(
            "const {{ m, put, get, byte, real, far }} = new WebAssembly.Instance(new WebAssembly.Module({module})).exports, i = {index}; \
             const trap = f => {{ try {{ return f() }} catch (e) {{ return e.message }} }}; const out = []; \
             put(i(4), -5); new Int32Array(m.buffer)[25002] = 0x80000001 | 0; \
             out.push(new Int32Array(m.buffer)[25001], get(i(4)), get(i(8)), byte(i(8)), real(i(1), -1.5), new Uint8Array(m.buffer)[70008]); \
             out.push(trap(() => get(i(262144 - 100004))), trap(() => get(i(262144 - 100003))), trap(() => far(i(0))), trap(() => far(i(262144))), trap(() => get(i(-1)))); \
             m.grow(i(1)); out.push(get(i(262144 - 100003))); out.join()"
        );
        let out = "out of bounds memory access";
        both(&text, &format!("-5,-5,-2147483647,-128,-1.5,191,0,{out},{out},{out},{out},0"));
    }
}

/// Each may grow to 4 GiB, and the addresses for that are limited for an isolate: others still get theirs when one has taken all it can.
#[test]
fn shared_memories_do_not_take_all_addresses() {
    let make = "const make = () => new WebAssembly.Memory({ initial: 1, maximum: 65536, shared: true })";
    both(&format!("{make}; let n = 0; for (let i = 0; i < 2000; i++) n += make().buffer.byteLength; n"), "131072000");
    both(&format!("{make}; const kept = []; try {{ for (;;) kept.push(make()) }} catch (e) {{ [e.name, kept.length > 10, kept.length <= 32].join() }}"), "RangeError,true,true");
    both("const all = []; try { for (;;) all.push(new SharedArrayBuffer(8, { maxByteLength: 2 ** 31 - 1 })) } catch (e) { [e.name, all.length <= 65].join() }", "RangeError,true");
}

#[test]
fn a_module_memory_too_large_to_allocate_fails_to_instantiate() {
    for declared in ["i64 68719476736", "i64 262145"] {
        let module = wasm(&format!("(module (memory {declared}))"));
        both(&throws(&format!("new WebAssembly.Instance(new WebAssembly.Module({module}))")), "RangeError");
    }
}
