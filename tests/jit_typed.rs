//! What typed arrays have at an index and take there, in the interpreter and in machine code, which both reach into the buffer themselves; what is expected is
//! what V8 gives.

use std::num::NonZeroUsize;

use j8builtins::Builtins;
use j8executor::{EventLoopSet, Executor, WebAssembly};
use j8framework::{ScriptKind, Source, Value};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows and the body of a function, which is run with each kind for `Kind`.
const OF_EACH: [(&str, &str); 3] = [
    (
        "stores and loads of",
        "const T = KindArray, a = new T(16), vals = [0, -0, 1, -1, 1.5, 2.5, -0.5, 0.5, 127, 128, 254.5, 255.5, 256, 32768, 65535.9, 2147483647, 2147483648, 4294967295, -2147483649, 1e10, 9007199254740992, 1e300, -1e300, 3.4e38, 1e-46, Infinity, -Infinity, NaN];
const put = (a, i, v) => { a[i] = v; }, get = (a, i) => a[i];
const out = [];
for (let r = 0; r < 60; r++) for (let j = 0; j < vals.length; j++) { put(a, j % 16, vals[j]); const x = get(a, j % 16); if (r === 59) out.push(Object.is(x, -0) ? '-0' : x); }
return out.join();",
    ),
    (
        "a loop over",
        "const a = new KindArray(64); let s = 0;
for (let r = 0; r < 50; r++) for (let i = 0; i < 64; i++) { a[i] = a[i] * 0.5 + i * 3 - r; s += a[i]; }
return s + ' ' + a.join();",
    ),
    (
        "integers into",
        "const a = new KindArray(8); let s = 0;
for (let i = 0; i < 3000; i++) { a[i & 7] = (i * 2654435761) | 0; s = (s + a[(i + 3) & 7]) % 1e9; }
return s + ' ' + a.join();",
    ),
];

/// The kinds and what each body gives with it.
const KINDS: [(&str, [&str; 3]); 10] = [
    (
        "Int8",
        [
            "0,0,1,-1,1,2,0,0,127,-128,-2,-1,0,0,-1,-1,0,-1,-1,0,0,0,0,0,0,0,0,0",
            "65997 -96,-90,-84,-78,-72,-66,-60,-54,-48,-42,-36,-30,-24,-18,-12,-6,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,117,124,1,71,7,13,121,-113,-125,27,-113,39,-102,49,-127,-89,-126,51,-114,63,-102,75,81,-84,93,99,105,-60",
            "-1461 -80,97,18,-61,116,37,-42,-121",
        ],
    ),
    (
        "Uint8",
        [
            "0,0,1,255,1,2,0,0,127,128,254,255,0,0,255,255,0,255,255,0,0,0,0,0,0,0,0,0",
            "408888 245,249,64,86,221,227,233,239,244,248,237,106,44,15,252,58,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,119,125,131,137,143,149,155,161,167,173,179,185,191,197,203,209,215,221,227,233,239,245,243,253,255,5,241,247",
            "381771 176,97,18,195,116,37,214,135",
        ],
    ),
    (
        "Uint8Clamped",
        [
            "0,0,1,0,2,2,0,0,127,128,254,255,255,255,255,255,255,255,0,255,255,255,0,255,0,255,0,0",
            "430565 0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,6,12,18,24,30,36,42,48,54,60,66,72,78,84,90,96,102,108,114,120,126,132,138,144,150,156,162,168,174,180,186,192,198,204,210,216,222,228,234,240,246,252,255,255,255,255,255",
            "381480 255,0,255,255,0,255,0,255",
        ],
    ),
    (
        "Int16",
        [
            "0,0,1,-1,1,2,0,0,127,128,254,255,256,-32768,-1,-1,0,-1,-1,-7168,0,0,0,0,0,0,0,0",
            "439635 -96,-90,-84,-78,-72,-66,-60,-54,-48,-42,-36,-30,-24,-18,-12,-6,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,119,125,131,137,143,149,155,161,167,173,179,185,191,197,203,209,215,221,227,233,239,245,251,257,263,269,275,281",
            "32075 17584,-16799,14354,-20029,11124,-23259,7894,-26489",
        ],
    ),
    (
        "Uint16",
        [
            "0,0,1,65535,1,2,0,0,127,128,254,255,256,32768,65535,65535,0,65535,65535,58368,0,0,0,0,0,0,0,0",
            "6040887 1954,32710,172,1972,16328,62,964,8142,65520,214,2012,16358,8,238,2036,16378,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,119,125,131,137,143,149,155,161,167,173,179,185,191,197,203,209,215,221,227,233,239,245,251,257,263,269,275,281",
            "98205003 17584,48737,14354,45507,11124,42277,7894,39047",
        ],
    ),
    (
        "Int32",
        [
            "0,0,1,-1,1,2,0,0,127,128,254,255,256,32768,65535,2147483647,-2147483648,-1,2147483647,1410065408,0,0,0,0,0,0,0,0",
            "439635 -96,-90,-84,-78,-72,-66,-60,-54,-48,-42,-36,-30,-24,-18,-12,-6,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,119,125,131,137,143,149,155,161,167,173,179,185,191,197,203,209,215,221,227,233,239,245,251,257,263,269,275,281",
            "497619275 677266608,-963264927,1691170834,50639299,-1589892236,1064543525,-575988010,2078447751",
        ],
    ),
    (
        "Uint32",
        [
            "0,0,1,4294967295,1,2,0,0,127,128,254,255,256,32768,65535,2147483647,2147483648,4294967295,2147483647,1410065408,0,0,0,0,0,0,0,0",
            "195114670827 1952,32678,262060,2097074,16777144,134217663,1073741772,10,464,4054,32732,262114,2097128,16777198,134217716,1073741818,0,5,11,17,23,29,35,41,47,53,59,65,71,77,83,89,95,101,107,113,119,125,131,137,143,149,155,161,167,173,179,185,191,197,203,209,215,221,227,233,239,245,251,257,263,269,275,281",
            "358628683 677266608,3331702369,1691170834,50639299,2705075060,1064543525,3718979286,2078447751",
        ],
    ),
    (
        "Float16",
        [
            "0,-0,1,-1,1.5,2.5,-0.5,0.5,127,128,254.5,255.5,256,32768,Infinity,Infinity,Infinity,Infinity,-Infinity,Infinity,Infinity,Infinity,-Infinity,Infinity,0,Infinity,-Infinity,NaN",
            "442054.5576171875 -96,-90,-84,-78,-72,-66,-60,-54,-48,-42,-36,-30,-24,-18,-12,-6,0,6,12,18,24,30,36,42,48,54,60,66,72,78,84,90,96,102,108,114,120,126,132,138,144,150,156,162,168,174,180,186,192,198,204,210,216,222,228,234,240,246,252,258,264,270,276,282",
            "NaN Infinity,-Infinity,Infinity,Infinity,-Infinity,Infinity,-Infinity,Infinity",
        ],
    ),
    (
        "Float32",
        [
            "0,-0,1,-1,1.5,2.5,-0.5,0.5,127,128,254.5,255.5,256,32768,65535.8984375,2147483648,2147483648,4294967296,-2147483648,10000000000,9007199254740992,Infinity,-Infinity,3.3999999521443642e+38,0,Infinity,-Infinity,NaN",
            "442048.00057286024 -96,-90,-84,-78,-72,-66,-60,-54,-48,-42,-36,-30,-24,-18,-12,-6,0,6,12,18,24,30,36,42,48,54,60,66,72,78,84,90,96,102,108,114,120,126,132,138,144,150,156,162,168,174,180,186,192,198,204,210,216,222,228,234,240,246,252,258,264,270,276,282",
            "497624104 677266624,-963264896,1691170816,50639300,-1589892224,1064543552,-575988032,2078447744",
        ],
    ),
    (
        "Float64",
        [
            "0,-0,1,-1,1.5,2.5,-0.5,0.5,127,128,254.5,255.5,256,32768,65535.9,2147483647,2147483648,4294967295,-2147483649,10000000000,9007199254740992,1e+300,-1e+300,3.4e+38,1e-46,Infinity,-Infinity,NaN",
            "442048.0000000003 -96,-90,-84.00000000000001,-78.00000000000003,-72.00000000000003,-66.00000000000003,-60.000000000000036,-54.00000000000004,-48.00000000000004,-42.00000000000005,-36.00000000000006,-30.000000000000064,-24.000000000000068,-18.00000000000007,-12.000000000000078,-6.000000000000085,-8.526512829121202e-14,5.999999999999908,11.9999999999999,17.999999999999886,23.999999999999886,29.999999999999886,35.999999999999886,41.99999999999987,47.99999999999987,53.99999999999986,59.99999999999986,65.99999999999986,71.99999999999984,77.99999999999984,83.99999999999983,89.99999999999983,95.99999999999983,101.99999999999983,107.99999999999983,113.9999999999998,119.9999999999998,125.9999999999998,131.9999999999998,137.99999999999977,143.99999999999977,149.99999999999977,155.99999999999977,161.99999999999977,167.99999999999977,173.99999999999977,179.99999999999974,185.99999999999974,191.99999999999974,197.99999999999974,203.99999999999972,209.99999999999972,215.99999999999972,221.99999999999972,227.99999999999972,233.99999999999972,239.99999999999972,245.99999999999966,251.99999999999966,257.99999999999966,263.99999999999966,269.99999999999966,275.99999999999966,281.99999999999966",
            "497619275 677266608,-963264927,1691170834,50639299,-1589892236,1064543525,-575988010,2078447751",
        ],
    ),
];

/// What it shows, the body of a function and what it gives.
const CASES: [(&str, &str, &str); 12] = [
    (
        "past the end and no index",
        "const a = new Int32Array([1, 2, 3]), get = (a, i) => a[i], put = (a, i, v) => { a[i] = v; return a[i]; }, out = [];
for (let r = 0; r < 200; r++) get(a, r % 3), put(a, r % 3, r);
for (const i of [3, -1, 1.5, -0, NaN, 4294967296, '1', 'x', '-0', 1e20]) out.push(String(get(a, i)), String(put(a, i, 7)));
for (let r = 0; r < 200; r++) get(a, r % 5), put(a, r % 5, r);
return out.join() + ' ' + a.join() + ' ' + Object.keys(a).join();",
        "undefined,undefined,undefined,undefined,undefined,undefined,198,7,undefined,undefined,undefined,undefined,199,7,undefined,7,undefined,undefined,undefined,undefined 195,196,197 0,1,2,x",
    ),
    (
        "the first index past the end, in a loop",
        "const a = new Uint8Array(100).fill(3); let s = 0;
for (let r = 0; r < 60; r++) { let i = 0, v; while ((v = a[i]) !== undefined) { s += v; i++; } s += i; }
return String(s);",
        "24000",
    ),
    (
        "what is no number",
        "const a = new Float64Array(4), b = new Int16Array(4), put = (a, i, v) => { a[i] = v; }, out = [];
for (let r = 0; r < 300; r++) { put(a, r & 3, r + 0.5); put(b, r & 3, r + 0.5); }
let n = 0;
for (const v of ['7', undefined, null, true, { valueOf() { n++; return 5; } }, [], '0x10']) { put(a, 1, v); out.push(a[1]); put(b, 1, v); out.push(b[1]); }
for (const v of [1n, Symbol()]) try { put(a, 1, v); } catch (e) { out.push(e.name); }
return out.join() + n;",
        "7,7,NaN,0,0,0,1,1,5,5,0,0,16,16,TypeError,TypeError2",
    ),
    (
        "two kinds at one place",
        "const get = (a, i) => a[i], put = (a, i, v) => { a[i] = v; }, x = new Uint8Array(4), y = new Float32Array(4), z = [0, 0, 0, 0]; let s = 0;
for (let r = 0; r < 900; r++) { const a = [x, y, z][r % 3]; put(a, r & 3, r / 4); s += get(a, r & 3); }
return s + ' ' + x + ' ' + y + ' ' + z;",
        "101025 222,224,223,222 223,222.25,224.5,223.75 224,223.25,222.5,224.75",
    ),
    (
        "views of one buffer",
        "const f = new Float64Array(8), b = new Uint8Array(f.buffer), u = new Uint32Array(f.buffer, 8, 6); let s = 0;
for (let i = 0; i < 2000; i++) { f[i & 7] = i / 3; b[(i * 5) & 63] = i; u[i % 6] = i * 7919; s = (s + b[i & 63] + u[(i + 1) % 6]) % 1e9; if (!(f[i & 7] > 1e300)) s += f[i & 7] % 5 | 0; }
return s + ' ' + b.join();",
        "298897617 0,205,0,0,0,192,206,64,82,109,241,207,65,140,241,0,150,241,240,0,133,16,241,0,116,47,241,0,99,78,241,0,171,170,170,170,170,202,132,64,85,85,85,85,85,205,132,64,0,0,0,0,0,208,132,64,171,170,170,170,170,210,132,64",
    ),
    (
        "a buffer detached in the loop",
        "const a = new Int32Array(8).fill(5); let s = 0, u = 0; const look = (a, i) => a[i], drop = i => { if (i === 1500) a.buffer.transfer(); };
for (let i = 0; i < 2000; i++) { drop(i); const v = look(a, i & 7); if (v === undefined) u++; else s += v; a[i & 7] = 5; }
return s + ' ' + u + ' ' + a.length;",
        "7500 500 0",
    ),
    (
        "a buffer that shrinks and grows",
        "const buf = new ArrayBuffer(64, { maxByteLength: 1 << 16 }), a = new Uint16Array(buf, 8, 8), t = new Uint16Array(buf, 8), out = []; let u = 0, s = 0;
const look = (a, i) => a[i], put = (a, i, v) => { a[i] = v; };
for (let i = 0; i < 6000; i++) {
if (i === 2000) buf.resize(16); if (i === 3000) buf.resize(32); if (i === 4000) buf.resize(1 << 16);
put(a, i & 7, i); put(t, i & 15, i); for (const x of [look(a, i & 7), look(t, i & 15)]) if (x === undefined) u++; else s += x;
if (i % 1000 === 999) out.push(a.length, t.length);
}
return out.join() + ' ' + s + ' ' + u;",
        "8,28,8,28,0,4,8,12,8,32764,8,32764 30741992 2000",
    ),
    (
        "shared memory",
        "const b = new SharedArrayBuffer(16, { maxByteLength: 4096 }), a = new Int32Array(b), c = new Int32Array(b, 0, 4); let s = 0;
for (let i = 0; i < 3000; i++) { if (i === 1000) b.grow(4096); a[i & 7] = i; c[i & 3] += 1; const v = a[i & 7]; s += v === undefined ? 1 : v; }
return s + ' ' + c.join() + ' ' + a.length;",
        "4249750 2994,2995,2996,2997 1024",
    ),
    (
        "a subclass and properties of its own",
        "class V extends Float32Array { get first() { return this[0]; } set first(v) { this[0] = v; } } const v = new V(4); v.name = 'n'; v[Symbol.iterator] = null; let s = 0;
for (let i = 0; i < 2000; i++) { v[i & 3] = i / 2; v.first = v.first + 1; s += v[i & 3]; }
return s + v.name + v.length;",
        "1000000n4",
    ),
    (
        "a WebAssembly memory that grows",
        "const m = new WebAssembly.Memory({ initial: 1, maximum: 4 }); let a = new Int32Array(m.buffer), s = 0, u = 0; const look = (a, i) => a[i], put = (a, i, v) => { a[i] = v; };
for (let i = 0; i < 3000; i++) { if (i === 1000) m.grow(1); if (i === 2000) { m.grow(1); a = new Int32Array(m.buffer); } put(a, i & 15, i); const v = look(a, i & 15); if (v === undefined) u++; else s += v; }
return s + ' ' + u + ' ' + a.length + ' ' + a[3];",
        "2999000 1000 49152 2995",
    ),
    (
        "one hash",
        "const k = new Uint32Array(64), w = new Uint32Array(64), d = new Uint8Array(256), h = new Uint32Array(8); for (let i = 0; i < 64; i++) k[i] = Math.imul(i + 1, 2654435761); for (let i = 0; i < 256; i++) d[i] = i * 7;
const rotr = (x, n) => x >>> n | x << 32 - n;
for (let p = 0; p + 64 <= 256; p += 64) { for (let r = 0; r < 20; r++) {
for (let i = 0, j = p; i < 16; i++, j += 4) w[i] = d[j] << 24 | d[j + 1] << 16 | d[j + 2] << 8 | d[j + 3];
for (let i = 16; i < 64; i++) { const a = w[i - 15], b = w[i - 2]; w[i] = w[i - 16] + (rotr(a, 7) ^ rotr(a, 18) ^ a >>> 3) + w[i - 7] + (rotr(b, 17) ^ rotr(b, 19) ^ b >>> 10); }
let a = h[0], e = h[4]; for (let i = 0; i < 64; i++) { const t = (h[7] + rotr(e, 6) + k[i] + w[i]) >>> 0; h[7] = h[6]; h[6] = h[5]; h[5] = e; e = (h[3] + t) >>> 0; h[3] = a; a = (t + rotr(a, 2)) >>> 0; } h[0] = a; h[4] = e; } }
return Array.from(h, x => x.toString(16)).join();",
        "fe3e5d0,0,0,76649bdd,b129bce7,ee9cce8,1b9e89d9,33af4caf",
    ),
    (
        "pixels",
        "const w = 32, p = new Uint8ClampedArray(w * w * 4), q = new Uint8ClampedArray(w * w * 4); for (let i = 0; i < p.length; i++) p[i] = i * 31 % 400 - 50;
for (let y = 0; y < w; y++) for (let x = 0; x < w; x++) { const o = (y * w + x) * 4; for (let c = 0; c < 3; c++) { let s = 0; for (let d = -1; d <= 1; d++) s += p[(y * w + Math.min(w - 1, Math.max(0, x + d))) * 4 + c]; q[o + c] = s / 3 * 1.2 - 10; } q[o + 3] = 255; }
let h = 0; for (const b of q) h = (h * 31 + b) | 0; return String(h);",
        "554020493",
    ),
];

#[test]
fn elements_are_what_v8_has() {
    let platform = DefaultPlatform::default();
    for (how, tier) in [("interpreted", None), ("compiled at once", Some(0)), ("compiled later", Some(50))] {
        EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
            let executor = tier.map_or_else(Executor::default, |n| Executor::default().with_tier(Jit::from(n)));
            let js = set.spawn(executor, &WebAssembly::from(Builtins));
            let run = |what: &str, body: &str, want: &str| {
                let text = format!("globalThis.got = new Function({body:?})()");
                js.eval(&Source { text: &text, file: "typed.js" }, ScriptKind::Classic).unwrap_or_else(|e| panic!("{what}, {how}: {e:?}"));
                js.enter(|a| {
                    let got = a.get_named(Value::Object(a.context.global), "got").and_then(|v| a.to_string(v)).expect("a string");
                    assert_eq!(&**got, want, "{what}, {how}");
                });
            };
            for (kind, wants) in KINDS {
                for ((what, body), want) in OF_EACH.into_iter().zip(wants) {
                    run(&format!("{what} {kind}"), &body.replace("KindArray", &format!("{kind}Array")), want);
                }
            }
            for (what, body, want) in CASES {
                run(what, body, want);
            }
        });
    }
}
