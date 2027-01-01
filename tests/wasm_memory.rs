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
                let wasm = WebAssembly::from(Builtins);
                let wasm = match executor.wasm_tier() {
                    Some(t) => wasm.with_tier(t),
                    None => wasm,
                };
                let js = set.spawn(executor, &wasm);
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
fn a_module_with_a_shared_memory_is_refused() {
    for memory in ["(memory 1 1 shared)", r#"(import "a" "b" (memory 1 1 shared))"#] {
        let module = wasm(&format!("(module {memory})"));
        both(&throws(&format!("new WebAssembly.Module({module})")), "CompileError");
        both(&format!("WebAssembly.validate({module})"), "false");
    }
}

#[test]
fn a_module_memory_too_large_to_allocate_fails_to_instantiate() {
    for declared in ["i64 68719476736", "i64 262145"] {
        let module = wasm(&format!("(module (memory {declared}))"));
        both(&throws(&format!("new WebAssembly.Instance(new WebAssembly.Module({module}))")), "RangeError");
    }
}
