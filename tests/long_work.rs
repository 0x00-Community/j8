//! Work that goes over a lot of memory at once gives what doing it piece by piece gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{ScriptKind, Source};
use j8platform::DefaultPlatform;

fn text(source: &str) -> String {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default(), &WebAssembly::from(Builtins));
        let v = js.eval(&Source { text: source, file: "long.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{source}: {e:?}"));
        js.enter(|a| {
            let v = a.local(&v);
            a.to_string(v).expect("a string").to_string()
        })
    })
}

#[test]
fn join_writes_nothing_for_holes() {
    for (source, expected) in [
        ("new Array(4).join('ab')", "ababab"),
        ("new Array(1).join('ab')", ""),
        ("new Array(0).join('ab')", ""),
        ("const a = [1, 'x', null]; a.length = 6; a.join()", "1,x,,,,"),
        ("const a = []; a.length = 3; a[0] = 7; a.join('-')", "7--"),
        ("const a = new Array(3); a.join('é') + a.join('\\u{1F600}').length", "éé4"),
        ("new Array(2 ** 20).join('ab').length", "2097150"),
        ("const a = []; a.length = 2 ** 32 - 1; a.join('').length", "0"),
        ("try { new Array(2 ** 32 - 1).join('ab') } catch (e) { e.name }", "RangeError"),
    ] {
        assert_eq!(text(source), expected, "{source}");
    }
}

/// What looks like a hole and is none.
#[test]
fn join_reads_what_is_there() {
    for (source, expected) in [
        ("const a = new Array(5); a[3] = 'x'; a.join()", ",,,x,"),
        ("const a = [1, 2, 3, 4]; delete a[1]; a.length = 5; a.join()", "1,,3,4,"),
        ("Array.prototype[2] = 'p'; new Array(4).join()", ",,p,"),
        ("Object.prototype[1] = 'o'; new Array(3).join()", ",o,"),
        ("const a = new Array(3); Object.setPrototypeOf(a, { 1: 'q', join: a.join }); a.join()", ",q,"),
        ("const a = new Array(3); Object.defineProperty(a, 1, { get: () => 'g' }); a.join()", ",g,"),
        ("const a = [[1, 2]]; a.length = 3; a.join(';')", "1,2;;"),
        ("Array.prototype.join.call({ length: 3, 1: 'k' })", ",k,"),
    ] {
        assert_eq!(text(source), expected, "{source}");
    }
}

/// (memory (export "m") 64) (func (export "f") (param i32 i32 i32) (memory.fill (local.get 0) (local.get 1) (local.get 2)))
const FILL: &str = "const { f, m } = new WebAssembly.Instance(new WebAssembly.Module(new Uint8Array([0,97,115,109,1,0,0,0, 1,7,1,96,3,127,127,127,0, 3,2,1,0, 5,4,1,0,192,0, 7,9,2,1,102,0,0,1,109,2,0, 10,13,1,11,0, 32,0,32,1,32,2, 252,11,0, 11]))).exports;
    const b = new Uint8Array(m.buffer); const sum = () => { let s = 0; for (let i = 0; i < b.length; i += 4093) s += b[i]; return s };";

#[test]
fn a_long_fill_writes_its_range_only() {
    const MIB: usize = 1 << 20;
    for len in [0, 1, MIB - 1, MIB, MIB + 1, 2 * MIB, 3 * MIB + 5] {
        let source = format!("{FILL} f(3, 9, {len}); [b[2], b.indexOf(9), b.lastIndexOf(9), b.subarray(3, 3 + {len}).every(x => x === 9)].join()");
        let ends = if len == 0 { "-1,-1".to_owned() } else { format!("3,{}", len + 2) };
        assert_eq!(text(&source), format!("0,{ends},true"), "{len}");
    }
}

#[test]
fn a_fill_out_of_bounds_writes_nothing() {
    for args in ["1, 9, 4194304", "4194305, 9, 0", "0, 9, -1", "-1, 9, 2"] {
        assert_eq!(text(&format!("{FILL} let r; try {{ f({args}); r = 'ran' }} catch (e) {{ r = e.constructor === WebAssembly.RuntimeError }} [r, sum()].join()")), "true,0", "{args}");
    }
}
