//! Bitwise operators and `Math.imul` in machine code, of numbers that are no `i32` and of what is no number: each case gives what V8 gives, from the first call
//! on, after some, and with the code made in the background.

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8jit::Jit;
use j8platform::DefaultPlatform;

/// What it shows, the script, and its value in V8.
const CASES: [(&str, &str, &str); 30] = [
    (
        "or, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x | y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,-2147483648,-511,-1,0,2147483647,-2147483648,-2147483648,2147483647,-1,1024,1,-1,0,-512,0,1024,1,-1024,0,2147483647,-1,0,0,-2147483648,0,0,0,0,-2147483647,-1,4096,2147483647,-1,-2147483648,2147483647,-1,-1,1025,-1,-1,-512,0,1024,0,-1023,-1024,0,2147483647,-1,0,0,-2147483648,0,0,0,1,-1,-512,2147483647,-2147483648,-1,2147483647,-1,1,-1,-1,0,-1,0,1024,0,-1024,1,-1024,4096,2147483647,-1,0,0,-2147483648",
    ),
    (
        "or, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x | y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "-234051,3,3,3,3,3,3,15,15,3,3,3,3,7,7,3,3,7,7,3,3,3,3,3,3,15,15,3,3,3,3,7,7,3,3,7,7",
    ),
    (
        "and, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x & y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,0,4096,0,2147483647,0,0,1,-1,0,0,-1,0,0,0,0,0,-1024,0,0,4096,0,0,0,0,0,0,0,0,-512,0,0,0,0,0,1,0,0,0,0,0,0,0,0,0,0,0,4096,0,0,0,0,0,0,0,0,-2147483648,0,4096,0,0,0,0,0,1,1024,0,-512,0,0,0,0,0,0,0,0,0,0,0,0",
    ),
    (
        "and, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x & y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "322560,0,0,0,0,1,1,0,0,0,0,3,3,3,3,0,0,1,1,0,0,0,0,1,1,0,0,0,0,3,3,3,3,0,0,1,1",
    ),
    (
        "xor, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x ^ y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,-2147483648,-511,-4097,0,0,-2147483648,-2147483648,2147483646,0,1024,1,0,0,-512,0,1024,1,0,0,2147483647,-4097,0,0,-2147483648,0,0,0,0,-2147483647,511,4096,2147483647,-1,-2147483648,2147483647,-2,-1,1025,-1,-1,-512,0,1024,0,-1023,-1024,0,2147479551,-1,0,0,-2147483648,0,0,0,1,2147483647,-512,2147479551,-2147483648,-1,2147483647,-1,1,-2,-1025,0,511,0,1024,0,-1024,1,-1024,4096,2147483647,-1,0,0,-2147483648",
    ),
    (
        "xor, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x ^ y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "-556611,3,3,3,3,2,2,15,15,3,3,0,0,4,4,3,3,6,6,3,3,3,3,2,2,15,15,3,3,0,0,4,4,3,3,6,6",
    ),
    (
        "shift left, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x << y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,1,-1,0,-2147483648,-2147483648,-2147483648,-2,-2147483648,0,1,-2147483648,0,-512,0,1024,0,-1024,0,0,0,0,0,0,0,0,0,0,1,-1,0,2147483647,0,-2147483648,2147483647,-2,0,1,-1,0,-512,0,1024,0,-2048,0,0,0,0,0,0,0,0,0,0,1,-1,0,2147483647,-2147483648,0,2147483647,-1,0,-2147483648,-1,0,0,0,1024,0,-1024,0,0,4096,0,0,0,0,0",
    ),
    (
        "shift left, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x << y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "817349,0,3,0,3,8,6,96,12288,0,3,24,24,56,384,0,3,40,96,0,3,0,3,8,6,96,12288,0,3,24,24,56,384,0,3,40,96",
    ),
    (
        "shift right, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x >> y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,1,-1,0,0,-2147483648,-2147483648,1073741823,-1,0,1,-1,0,-512,0,1024,0,-1024,0,0,0,0,0,0,0,0,0,0,1,-1,0,2147483647,-1,-2147483648,2147483647,-1,0,1,-1,0,-512,0,1024,0,-512,0,0,0,0,0,0,0,0,0,0,1,-1,0,2147483647,-2147483648,-1,2147483647,-1,0,0,-1,0,-1,0,1024,0,-1024,0,0,4096,0,0,0,0,0",
    ),
    (
        "shift right, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x >> y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "-52973,0,3,0,3,0,1,1,0,0,3,0,0,0,0,0,3,0,0,0,3,0,3,0,1,1,0,0,3,0,0,0,0,0,3,0,0",
    ),
    (
        "unsigned shift right, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x >>> y; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,1,4294967295,0,0,2147483648,2147483648,1073741823,1,0,1,1,0,4294966784,0,1024,0,4294966272,0,0,0,0,0,0,0,0,0,0,1,4294967295,0,2147483647,1,2147483648,2147483647,2147483647,0,1,4294967295,0,4294966784,0,1024,0,2147483136,0,0,0,0,0,0,0,0,0,0,1,4294967295,0,2147483647,2147483648,1,2147483647,4294967295,0,0,4294967295,0,1,0,1024,0,4294966272,0,0,4096,0,0,0,0,0",
    ),
    (
        "unsigned shift right, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x >>> y; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "209993,0,3,0,3,0,1,1,0,0,3,0,0,0,0,0,3,0,0,0,3,0,3,0,1,1,0,0,3,0,0,0,0,0,3,0,0",
    ),
    (
        "not, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => ~x; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "-1,-1,-2,0,-1,-2147483648,2147483647,2147483647,-2147483648,0,-1,-2,0,-1,511,-1,-1025,-1,1023,-1,-1,-4097,-1,-1,-1,-1,-1,-1,-1,-2,0,-1,-2147483648,2147483647,2147483647,-2147483648,0,-1,-2,0,-1,511,-1,-1025,-1,1023,-1,-1,-4097,-1,-1,-1,-1,-1,-1,-1,-2,0,-1,-2147483648,2147483647,2147483647,-2147483648,0,-1,-2,0,-1,511,-1,-1025,-1,1023,-1,-1,-4097,-1,-1,-1,-1,-1",
    ),
    (
        "not, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => ~x; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "629691,-1,-4,-1,-4,-2,-4,-13,-4,-1,-4,-4,-4,-8,-4,-1,-4,-6,-4,-1,-4,-1,-4,-2,-4,-13,-4,-1,-4,-4,-4,-8,-4,-1,-4,-6,-4",
    ),
    (
        "Math.imul, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => Math.imul(x, y); const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,-512,-4096,0,1,0,0,2147483647,1,0,0,1,0,0,0,0,0,1048576,0,0,-4096,0,0,0,0,0,0,0,-2147483648,512,0,0,-2147483648,0,0,-1,0,1024,0,0,0,0,0,0,-1024,0,0,-4096,0,0,0,0,0,0,0,0,-2147483648,0,-4096,0,-2147483648,0,0,0,-1,-1024,0,512,0,0,0,0,0,0,0,0,0,0,0,0",
    ),
    (
        "Math.imul, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => Math.imul(x, y); let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "329512,0,0,0,0,3,3,36,36,0,0,9,9,21,21,0,0,15,15,0,0,0,0,3,3,36,36,0,0,9,9,21,21,0,0,15,15",
    ),
    (
        "or with a constant, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x | 0; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,1,-1,0,2147483647,-2147483648,-2147483648,2147483647,-1,0,1,-1,0,-512,0,1024,0,-1024,0,0,4096,0,0,0,0,0,0,0,1,-1,0,2147483647,-2147483648,-2147483648,2147483647,-1,0,1,-1,0,-512,0,1024,0,-1024,0,0,4096,0,0,0,0,0,0,0,1,-1,0,2147483647,-2147483648,-2147483648,2147483647,-1,0,1,-1,0,-512,0,1024,0,-1024,0,0,4096,0,0,0,0,0",
    ),
    (
        "or with a constant, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x | 0; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "-630891,0,3,0,3,1,3,12,3,0,3,3,3,7,3,0,3,5,3,0,3,0,3,1,3,12,3,0,3,3,3,7,3,0,3,5,3",
    ),
    (
        "unsigned shift by a constant, of numbers of every size",
        "const v = [0, -0, 1.5, -1.5, -0.9, 2147483647, 2147483648, -2147483648, -2147483649, 4294967295, 4294967296, 4294967297.9, -4294967297.9, 9007199254740993, 2 ** 62 - 512, 2 ** 62, 2 ** 62 + 1024, -(2 ** 62), 2 ** 63 - 1024, 2 ** 63, -(2 ** 63), 2 ** 63 + 4096, 2 ** 84 + 2 ** 33, 1e300, NaN, Infinity, -Infinity]; const f = (x, y) => x >>> 0; const out = []; for (let r = 0; r < 60; r++) for (let i = 0; i < v.length; i++) { const t = f(v[i], v[(i * 7 + r) % v.length]); if (r % 20 === 0) out.push(Object.is(t, -0) ? '-0' : t); } out.join()",
        "0,0,1,4294967295,0,2147483647,2147483648,2147483648,2147483647,4294967295,0,1,4294967295,0,4294966784,0,1024,0,4294966272,0,0,4096,0,0,0,0,0,0,0,1,4294967295,0,2147483647,2147483648,2147483648,2147483647,4294967295,0,1,4294967295,0,4294966784,0,1024,0,4294966272,0,0,4096,0,0,0,0,0,0,0,1,4294967295,0,2147483647,2147483648,2147483648,2147483647,4294967295,0,1,4294967295,0,4294966784,0,1024,0,4294966272,0,0,4096,0,0,0,0,0",
    ),
    (
        "unsigned shift by a constant, of what is no number",
        "const v = [undefined, null, true, '12', 'x', '4294967299', [7], {}, { valueOf: () => 2 ** 33 + 5 }]; const f = (x, y) => x >>> 0; let t = 0; for (let i = 0; i < 1200; i++) t = (t + f(i * 1e7, i)) % 1000003; const out = [t]; for (let r = 0; r < 60; r++) for (const x of v) { const a = f(x, 3.5), b = f(3.5, x); if (r % 30 === 0) out.push(a, b); } out.join()",
        "67292,0,3,0,3,1,3,12,3,0,3,3,3,7,3,0,3,5,3,0,3,0,3,1,3,12,3,0,3,3,3,7,3,0,3,5,3",
    ),
    (
        "a sum that overflows and is cut",
        "const f = n => { let s = 0; for (let i = 0; i < n; i++) s = (s + i * 7) | 0; return s; }; [f(30000), f(40000), f(50000)].join()",
        "-1145072296,1304892704,159890408",
    ),
    ("products that overflow and are cut", "const f = n => { let s = 1; for (let i = 0; i < n; i++) s = Math.imul(s, 31) + i | 0; return s; }; [f(3000), f(4000)].join()", "601753309,323564497"),
    ("an unsigned hash", "const f = n => { let h = 2166136261; for (let i = 0; i < n; i++) h = ((h ^ (i & 255)) * 403) >>> 0; return h; }; [f(3000), f(4000)].join()", "1198161293,1483655397"),
    ("a product past 2 ** 53 before it is cut", "const f = n => { let h = 1; for (let i = 0; i < n; i++) h = (h * 16777619 + i) | 0; return h; }; [f(3000), f(4000)].join()", "523340111,-439212816"),
    (
        "an unsigned result as an index",
        "const a = new Array(16).fill(0); let h = 1; for (let i = 0; i < 4000; i++) { h = (h * 1103515245 + 12345) >>> 0; a[h >>> 28]++; } a.join()",
        "255,221,251,250,264,277,239,257,284,246,248,251,243,233,247,234",
    ),
    ("numbers that get too large half way", "const f = x => x | 0; let t = 0; for (let i = 0; i < 4000; i++) t = (t + f(i < 2000 ? i * 3e6 : 2 ** 70 + i * 2 ** 20)) % 1000003; t", "-912553"),
    (
        "a BigInt half way",
        "const f = (x, y) => x | y; let n = 0; for (let i = 0; i < 2000; i++) n += f(i * 3e6, 1) & 1; let e = ''; try { f(1n, 1); } catch (x) { e = x.name; } [n, f(5n, 2n), e].join()",
        "2000,7,TypeError",
    ),
    (
        "the order operands are converted in",
        "const log = []; const o = k => ({ valueOf() { log.push(k); return 2 ** 32 + k; } }); const f = (x, y) => x | y, g = (x, y) => Math.imul(x, y); for (let i = 0; i < 1000; i++) { f(i * 1e7, i); g(i * 1e7, i); } const r = [f(o(1), o(2)), g(o(3), o(4))]; r.concat(log).join()",
        "3,12,1,2,3,4",
    ),
    (
        "Math.imul with more or fewer arguments",
        "const f = (x, y) => [Math.imul(), Math.imul(x), Math.imul(x, y, 9)].join(); let s = ''; for (let i = 0; i < 1000; i++) s = f(i + 2 ** 31, 3); s",
        "0,0,-2147480651",
    ),
    (
        "another Math.imul half way",
        "const own = Math.imul; const f = (x, y) => Math.imul(x, y); let t = 0; for (let i = 0; i < 3000; i++) { if (i === 1500) Math.imul = (x, y) => x - y; t = (t + f(i * 5e6, 3)) % 1000003; } Math.imul = own; t + ',' + f(7, 8)",
        "407971,56",
    ),
];

#[test]
fn bitwise_operators_give_what_v8_gives() {
    // After how many calls or rounds, and whether the script goes on meanwhile
    let tiers =
        [("interpreted", None), ("compiled at once", Some((0, false))), ("compiled after 16", Some((16, false))), ("compiled after 500", Some((500, false))), ("in the background", Some((64, true)))];
    for (how, jit) in tiers {
        for (name, text, want) in CASES {
            let platform = DefaultPlatform::default();
            let mut isolate = Isolate::new(&platform, CreateParams::default());
            let jit = jit.map(|(threshold, behind)| if behind { Jit::from(threshold).in_background() } else { Jit::from(threshold) });
            let executor = jit.into_iter().fold(Executor::default(), Executor::with_tier);
            let context = isolate.create_context(&Builtins);
            let got = executor.eval(&mut isolate, &context, &Source { text, file: "int32.js" }).unwrap_or_else(|e| panic!("{name}, {how}: {e:?}"));
            isolate.enter(&context, &executor, |a| {
                let got = a.local(&got);
                assert_eq!(&**a.to_string(got).expect("a string"), want, "{name}, {how}");
            });
        }
    }
}
