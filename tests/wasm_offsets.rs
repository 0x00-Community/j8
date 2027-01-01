//! WebAssembly loads and stores with static offsets of every size, in every kind of memory: interpreted and in machine code they reach the same bytes, and trap at the same address.

use std::fmt::Write;
use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{ScriptKind, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// Each access and the method of `DataView` (after `get` or `set`) that does the same.
const LOADS: [(&str, &str); 14] = [
    ("i32.load", "Int32"),
    ("i64.load", "BigInt64"),
    ("f32.load", "Float32"),
    ("f64.load", "Float64"),
    ("i32.load8_s", "Int8"),
    ("i32.load8_u", "Uint8"),
    ("i32.load16_s", "Int16"),
    ("i32.load16_u", "Uint16"),
    ("i64.load8_s", "Int8"),
    ("i64.load8_u", "Uint8"),
    ("i64.load16_s", "Int16"),
    ("i64.load16_u", "Uint16"),
    ("i64.load32_s", "Int32"),
    ("i64.load32_u", "Uint32"),
];
const STORES: [(&str, &str); 9] = [
    ("i32.store", "Int32"),
    ("i64.store", "BigInt64"),
    ("f32.store", "Float32"),
    ("f64.store", "Float64"),
    ("i32.store8", "Int8"),
    ("i32.store16", "Int16"),
    ("i64.store8", "Int8"),
    ("i64.store16", "Int16"),
    ("i64.store32", "Int32"),
];

/// Around where an offset stops to fit in 16 bits, in 31 and in 32.
const OFFSETS: [u64; 9] = [0, 65_528, 65_535, 65_536, 70_001, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFF8, 0xFFFF_FFFF];
const WIDE_OFFSETS: [u64; 5] = [65_535, 65_536, 0x1_0000_0000, 0x7FFF_FFFF_FFFF_FFFF, 0xFFFF_FFFF_FFFF_FFFF];

/// `check(name, method, offset)` calls the access at the first and last addresses that are in the memory, and at some that are not.
const CHECK: &str = "
    const view = new DataView(memory.buffer), bytes = new Uint8Array(memory.buffer), length = memory.buffer.byteLength;
    for (let i = 0; i < length; i++) bytes[i] = i * 167 + (i >> 8) * 13 + 129;
    const size = (m) => m.startsWith('Big') ? 8 : +m.match(/\\d+$/)[0] / 8;
    const index = (x) => wide ? BigInt.asIntN(64, x) : Number(BigInt.asIntN(32, x));
    const trap = (f) => { try { return f(); } catch (e) { if (!(e instanceof WebAssembly.RuntimeError)) throw e; return 'trap'; } };
    const wrong = new Set();
    const check = (name, method, offset) => {
        const n = size(method), last = BigInt(length) - offset - BigInt(n), f = e[name + offset], top = (1n << (wide ? 64n : 32n)) - 1n;
        const at = [0n, 1n, last - 1n, last, last + 1n, last + BigInt(n), top, top - offset, top - offset + 1n].filter((x) => x >= 0n && x <= top);
        for (let round = 0; round < 24; round++) for (const a of at) {
            const inside = a + offset + BigInt(n) <= BigInt(length), i = Number(a + offset);
            let got, want = 'trap';
            if (name.includes('load')) {
                if (inside) { want = view['get' + method](i, true); if (name.startsWith('i64')) want = BigInt(want); }
                got = trap(() => f(index(a)));
            } else {
                const number = (round * 7919 + Number(a % 97n)) | 0, value = name.startsWith('i64') ? BigInt(number) : number;
                got = trap(() => f(index(a), value));
                if (inside) { got = view['get' + method](i, true); const b = new DataView(new ArrayBuffer(8)); b['set' + method](0, method.startsWith('Big') ? value : number, true); want = b['get' + method](0, true); }
            }
            if (!Object.is(got, want)) wrong.add(`${name} offset=${offset} at ${a}: ${got}, not ${want}`);
        }
    };
";

fn bytes(wat: &str) -> String {
    let buffer = wast::parser::ParseBuffer::new(wat).expect("the text");
    let mut module = wast::parser::parse::<wast::Wat<'_>>(&buffer).expect("a module");
    format!("{:?}", module.encode().expect("the bytes"))
}

/// Fails for every executor in which `script` gives something else; it has the exports of `wat` as `e`.
fn gives(what: &str, wat: &str, script: &str, expected: &str) {
    let platform = DefaultPlatform::default();
    let tiers = [0, 1, 7, 100].into_iter().flat_map(|n| [(format!("compiled after {n}"), Jit::from(n)), (format!("in the background after {n}"), Jit::from(n).in_background())]);
    let executors = core::iter::once(("interpreted".into(), Executor::default())).chain(tiers.map(|(how, jit)| (how, Executor::default().with_tier(jit))));
    let text = format!("(() => {{ const e = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array({}))).exports; {script} }})()", bytes(wat));
    let wrong: Vec<(String, String)> = executors
        .map(|(how, executor)| {
            EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
                let js = set.spawn(executor, &WebAssembly::from(Builtins));
                let got = js.eval(&Source { text: &text, file: "offsets.js" }, ScriptKind::Classic).expect("it runs");
                (
                    how,
                    js.enter(|a| {
                        let v = a.local(&got);
                        a.to_string(v).expect("a string").as_str().to_owned()
                    }),
                )
            })
        })
        .filter(|(_, got)| got != expected)
        .collect();
    assert!(wrong.is_empty(), "{what}: not {expected:?} but {wrong:?}");
}

/// Every access with every offset in memory `memory` of `memories`, whose addresses are `index`.
fn all(what: &str, memories: &str, memory: u32, index: &str, offsets: &[u64]) {
    let (mut functions, mut calls) = (String::new(), String::new());
    for &offset in offsets {
        for (name, method) in LOADS {
            let result = &name[..3];
            write!(functions, "(func (export \"{name}{offset}\") (param {index}) (result {result}) ({name} {memory} offset={offset} (local.get 0)))").expect("a string takes it");
            write!(calls, "check('{name}', '{method}', {offset}n);").expect("a string takes it");
        }
        for (name, method) in STORES {
            let value = &name[..3];
            write!(functions, "(func (export \"{name}{offset}\") (param {index} {value}) ({name} {memory} offset={offset} (local.get 0) (local.get 1)))").expect("a string takes it");
            write!(calls, "check('{name}', '{method}', {offset}n);").expect("a string takes it");
        }
    }
    let wat = format!("(module {memories} {functions})");
    gives(what, &wat, &format!("const memory = e.m, wide = {}; {CHECK} {calls} return [...wrong].slice(0, 5).join('; ');", index == "i64"), "");
}

#[test]
fn a_memory_is_reached_at_every_offset() {
    all("32-bit addresses", r#"(memory (export "m") 3)"#, 0, "i32", &OFFSETS);
}

#[test]
fn a_memory_of_64_bit_addresses_is_reached_at_every_offset() {
    all("64-bit addresses", r#"(memory (export "m") i64 3)"#, 0, "i64", &WIDE_OFFSETS);
}

#[test]
fn a_second_memory_is_reached_at_every_offset() {
    all("the second memory", r#"(memory 1) (memory (export "m") 3)"#, 1, "i32", &OFFSETS);
    all("the first of two", r#"(memory (export "m") 3) (memory 1)"#, 0, "i32", &OFFSETS);
}

/// A table behind the first 64 KiB, as compilers place a program's data, is read, changed and added up in loops.
#[test]
fn loops_over_data_behind_64_kib() {
    let wat = r#"(module (memory (export "m") 4)
        (func (export "fill") (param $n i32) (local $i i32)
            (loop $l (i32.store offset=131072 (i32.shl (local.get $i) (i32.const 2)) (i32.mul (local.get $i) (i32.const 3)))
                (br_if $l (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (local.get $n)))))
        (func (export "sum") (param $n i32) (result i32) (local $i i32) (local $sum i32)
            (loop $l (local.set $sum (i32.add (local.get $sum) (i32.load offset=131072 (i32.shl (local.get $i) (i32.const 2)))))
                (br_if $l (i32.lt_u (local.tee $i (i32.add (local.get $i) (i32.const 1))) (local.get $n))))
            (local.get $sum)))"#;
    gives("a table", wat, "let all = new Set(); for (let i = 0; i < 20; i++) { e.fill(1000); all.add(e.sum(1000)); } return [...all].join()", "1498500");
}

/// An access that was checked says nothing of one that reaches farther from the same address, and what was stored before a trap stays.
#[test]
fn each_access_is_checked_as_far_as_it_reaches() {
    let wat = r#"(module (memory (export "m") 2)
        (func (export "near") (param $a i32) (param $v i32) (result i32)
            (i32.store offset=4 (local.get $a) (local.get $v)) (i32.load offset=65536 (local.get $a)))
        (func (export "far") (param $a i32) (param $v i32) (result i32)
            (drop (i32.load offset=65536 (local.get $a))) (i32.store offset=4 (local.get $a) (local.get $v)) (i32.load offset=4 (local.get $a))))"#;
    let script = "const v = new DataView(e.m.buffer), all = new Set();
        for (let i = 1; i < 200; i++) {
            let near = 'no trap', far = 'no trap';
            const ok = e.near(65532, i) === 0 && e.far(65532, i) === i;
            v.setInt32(65537, 0, true); v.setInt32(65541, 0, true);
            try { e.near(65533, i); } catch (x) { near = x instanceof WebAssembly.RuntimeError; }
            const stored = v.getInt32(65537, true) === i;
            v.setInt32(65537, -1, true);
            try { e.far(65533, i); } catch (x) { far = x instanceof WebAssembly.RuntimeError; }
            all.add([ok, near, stored, far, v.getInt32(65537, true)].join(' '));
            v.setInt32(65536, 0, true); v.setInt32(65540, 0, true);
        }
        return [...all].join('; ');";
    gives("two accesses", wat, script, "true true true true -1");
}

/// What is out of a memory is in it once it has grown, also within one call.
#[test]
fn a_memory_that_grew_is_reached_farther() {
    let wat = r#"(module (memory 1 400)
        (func (export "grow") (result i32) (local $old i32)
            (local.set $old (memory.grow (i32.const 1)))
            (i32.store offset=65532 (i32.shl (local.get $old) (i32.const 16)) (i32.const 7))
            (i32.load offset=65532 (i32.shl (local.get $old) (i32.const 16))))
        (func (export "at") (param i32) (result i32) (i32.load offset=65536 (local.get 0))))"#;
    let script = "let out = []; try { e.at(0); out.push('no trap'); } catch (x) { out.push(x instanceof WebAssembly.RuntimeError); }
        let sevens = 0; for (let i = 0; i < 300; i++) { if (e.grow() === 7 && e.at(i * 65536 + 65532) === 7) sevens++; }
        try { e.at(300 * 65536); out.push('no trap'); } catch (x) { out.push(x instanceof WebAssembly.RuntimeError); }
        return [...out, sevens].join();";
    gives("growing", wat, script, "true,true,300");
}
