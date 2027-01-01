#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use j8builtins::Builtins;
use j8executor::Executor;
use j8framework::{CreateParams, Isolate, Source};
use j8platform::DefaultPlatform;

#[derive(Clone, Copy)]
enum Tier {
    Interpreter,
    Immediate,
    Threshold,
    Default,
}

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Immediate => "threshold 0",
            Self::Threshold => "threshold 64",
            Self::Default => "in the background",
        }
    }
}

struct Case {
    what: &'static str,
    text: &'static str,
    want: &'static str,
}

/// What they give is from V8.
const CASES: &[Case] = &[
    Case {
        what: "only the handler reads what the try block changed, thrown by a call",
        text: "const g = (i) => { if (i % 7 === 3) throw i; return i; }; function f(i) { let x = 1; try { x = 2; x += g(i); x = 50; } catch (e) { return x * 100 + e; } return x; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "1426508",
    },
    Case {
        what: "only the handler reads what the try block changed, thrown by the function",
        text: "function f(i) { let x = 1, y = 5; try { x = i; if (i % 5 === 0) throw 3; x = 7; y = x + i; if (i % 5 === 1) throw y; } catch (e) { return x * 1000 + y * 10 + e; } return 1; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "1621293200",
    },
    Case {
        what: "a call that is the last thing in the try block",
        text: "const g = (i) => { if (i % 9 === 0) throw 1; }; function f(i) { let r = 0; try { g(i); } catch { r = 10; } return r + i; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "8002450",
    },
    Case {
        what: "a call right behind the try block is not in it",
        text: "const g = (i) => { if (i % 9 === 0) throw 1; return 2; }; function f(i) { let r = 0; try { r = i; } catch { r = 1e6; } return r + g(i); } let n = 0; for (let i = 0; i < 4000; i++) { try { n += f(i); } catch (e) { n += e; } } n",
        want: "7116445",
    },
    Case {
        what: "calls of calls throw through functions that are gone into",
        text: "const a = (i) => { if (i % 11 === 5) throw { v: i }; return i; }; const b = (i) => a(i) + 1; const c = (i) => b(i) * 2; function f(i) { let k = i; try { k = c(i); } catch (e) { k = k * 3 + e.v; } return k; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "17460364",
    },
    Case {
        what: "what is gone into catches",
        text: "const a = (i) => { try { if (i % 4 === 1) throw i; return 1; } catch (e) { return e + 2; } }; const b = (i) => { let t = i; t += a(i); return t; }; let n = 0; for (let i = 0; i < 4000; i++) n += b(i); n",
        want: "10002000",
    },
    Case {
        what: "the callee has no handler for it and the caller has",
        text: "const a = (i) => { let s = 0; try { s = 1; } catch { s = 9; } if (i % 6 === 2) throw s; return s; }; function f(i) { try { return a(i); } catch (e) { return e * 100; } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "70033",
    },
    Case {
        what: "nested, and thrown again",
        text: "function f(i) { let t = \"\"; try { t += \"a\"; try { t += \"b\"; if (i % 3 === 0) throw 1; t += \"c\"; } catch (e) { t += \"d\" + e; if (i % 2 === 0) throw e + 1; } finally { t += \"f\"; } } catch (e) { t += \"g\" + e; } return t; } const seen = {}; for (let i = 0; i < 3000; i++) { const t = f(i); seen[t] = (seen[t] || 0) + 1; } JSON.stringify(seen)",
        want: "{\"abd1fg2\":500,\"abcf\":2000,\"abd1f\":500}",
    },
    Case {
        what: "finally after each way out",
        text: "function f(i) { const log = []; const r = (() => { for (let k = 0; k < 4; k++) { try { if (i % 5 === k) return k; if (i % 7 === k) break; if (i % 3 === k) continue; log.push(k); } finally { log.push(\"f\" + k); } } return -1; })(); return r + \":\" + log.join(\"\"); } let h = 0; for (let i = 0; i < 3000; i++) for (const ch of f(i)) h = (h * 31 + ch.charCodeAt(0)) | 0; h",
        want: "-1719136592",
    },
    Case {
        what: "finally returns something else, and swallows what was thrown",
        text: "function f(i) { try { if (i & 1) throw 1; return i; } finally { if (i % 4 === 3) return 1000; if (i % 4 === 2) return 7; } } let n = 0; for (let i = 0; i < 4000; i++) { try { n += f(i); } catch (e) { n -= e; } } n",
        want: "3004000",
    },
    Case {
        what: "finally breaks out of a loop",
        text: "function f(i) { let k = 0; while (true) { try { k++; if (k > i % 5) throw k; } finally { if (k > 2) break; } if (k > 10) break; } return k; } let n = 0; for (let i = 0; i < 4000; i++) { try { n += f(i); } catch (e) { n += e * 1000; } } n",
        want: "2407200",
    },
    Case {
        what: "the value of a return is worked out before finally",
        text: "function f(i) { let x = i; try { return x; } finally { x = -5; } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "7998000",
    },
    Case {
        what: "each round of a hot loop throws",
        text: "function f(m) { let n = 0; for (let i = 0; i < m; i++) { try { throw i; } catch (e) { n += e; } } return n; } f(20000)",
        want: "199990000",
    },
    Case {
        what: "seldom a round of a hot loop throws",
        text: "function f(m) { let n = 0, c = 0; for (let i = 0; i < m; i++) { try { n += i; if (i % 1000 === 999) throw c++; } catch (e) { n -= e; } } return n + \":\" + c; } f(50000)",
        want: "1249973775:50",
    },
    Case {
        what: "errors of the engine",
        text: "function f(o, i) { let w = 0; try { w = 1; w = o.x.y; w += null_or(i).z; } catch (e) { return w + (e instanceof TypeError ? 100 : 5000); } return w; } const null_or = (i) => i % 3 ? { z: i } : null; let n = 0; for (let i = 0; i < 4000; i++) n += f(i % 50 === 49 ? {} : { x: { y: 2 } }, i); n",
        want: "5370690",
    },
    Case {
        what: "a binding before it has a value",
        text: "function f(i) { try { if (i % 100 === 99) return late; let q = i; return q; } catch (e) { return e.name.length; } let late = 1; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "7916600",
    },
    Case {
        what: "objects that are not made yet, and stores put off, when it throws",
        text: "const g = (i) => { if (i % 8 === 0) throw i; return 1; }; function f(i) { let p = { a: i, b: { c: i + 1 } }; let q = 0; const add = () => { q += 1; }; try { p.a += 5; q = 3; add(); p.b.c = p.a + g(i); } catch (e) { return p.a + p.b.c * 2 + q * 3; } return p.b.c + q; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "10038500",
    },
    Case {
        what: "a constructor that throws",
        text: "class P { constructor(i) { this.i = i; if (i % 10 === 4) throw this; this.j = 1; } } function f(i) { try { return new P(i).j; } catch (e) { return e.i * 2 + (\"j\" in e ? 1e9 : 0); } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "1602800",
    },
    Case {
        what: "a recursion that catches in the middle",
        text: "const r = (d, i) => { if (d === 0) throw i; if (d === 3) { try { return r(d - 1, i); } catch (e) { return e + 100; } } return r(d - 1, i) + 1; }; let n = 0; for (let i = 0; i < 3000; i++) n += r(6, i); n",
        want: "4807500",
    },
    Case {
        what: "for...of an array",
        text: "function f(a) { let n = 0; for (const x of a) n += x; return n; } const a = [1, 2, 3, 4.5, 6]; let n = 0; for (let i = 0; i < 4000; i++) { a[0] = i; n += f(a); } n",
        want: "8060000",
    },
    Case {
        what: "for...of closes an iterator it leaves",
        text: "let closed = 0; const it = (k) => ({ [Symbol.iterator]() { let i = 0; return { next: () => ({ done: i >= k, value: i++ }), return() { closed++; return {}; } }; } }); function f(i) { let n = 0; for (const x of it(6)) { if (x === i % 9) break; if (x === 4 && i % 9 === 7) throw n; n += x; } return n; } let n = 0; for (let i = 0; i < 3000; i++) { try { n += f(i); } catch (e) { n += e * 7; } } n + \":\" + closed",
        want: "30637:2334",
    },
    Case {
        what: "what next and return give is no object",
        text: "const bad = (i) => ({ [Symbol.iterator]: () => ({ next: () => i % 2 ? 5 : { done: false, value: 1 }, return: () => 3 }) }); function f(i) { try { for (const x of bad(i)) break; } catch (e) { return e instanceof TypeError ? 1 : 100; } return 1000; } let n = 0; for (let i = 0; i < 2000; i++) n += f(i); n",
        want: "2000",
    },
    Case {
        what: "destructuring, which closes its iterator",
        text: "function f(a) { const [x, y = 9, ...z] = a; return x * 100 + y * 10 + z.length; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i % 3 ? [1, 2, 3, 4] : [i % 7]); n",
        want: "845412",
    },
    Case {
        what: "rest of none, one and many",
        text: "const g = (a, ...z) => z.length * 100 + (z[0] ?? 7) + (z[z.length - 1] ?? 3) + a; function f(i) { return g(i) + g(i, 1) + g(i, 1, 2, 3, 4, 5, 6) + g(2); } let n = 0; for (let i = 0; i < 4000; i++) { n += f(i); } n",
        want: "26918000",
    },
    Case {
        what: "only a rest parameter, which is written and kept",
        text: "const keep = []; const g = (...z) => { z[0] += 1; z.push(5); if (z[1] % 500 === 0) keep.push(z); return z[0] + z.length; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i, i, 2); n + \":\" + keep.length + \":\" + keep[3].join() + (keep[0] === keep[1])",
        want: "8018000:8:1501,1500,2,5false",
    },
    Case {
        what: "the array of a rest parameter is an array",
        text: "const g = (...z) => Array.isArray(z) && Object.getPrototypeOf(z) === Array.prototype ? z.map((x) => x * 2).reduce((a, b) => a + b, 0) : -1e9; let n = 0; for (let i = 0; i < 4000; i++) n += g(i, 2, 3); n",
        want: "16036000",
    },
    Case {
        what: "objects that are not made yet go into a rest parameter",
        text: "const g = (a, ...z) => z[1].v + z[0].v * 2 + a; function f(i) { const o = { v: i }; const r = g(1, o, { v: 3 }); o.v = 0; return r + o.v; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "16012000",
    },
    Case {
        what: "a function with a rest parameter throws and is caught by its caller",
        text: "const g = (a, ...z) => { if (z.length === 3) throw z; return a + z.length; }; function f(i) { try { return i % 5 ? g(i, 1) : g(i, 1, i, 3); } catch (e) { return e[1] + e.length * 10; } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "8025200",
    },
    Case {
        what: "a rest parameter behind defaults, which may throw before it is made",
        text: "const bad = (i) => { if (i % 6 === 1) throw i; return 4; }; let k = 0; const g = (a, b = bad(k), ...z) => a + b + z.length; function f(i) { k = i; try { return g(1, i % 2 ? undefined : 2, i, i); } catch (e) { return e; } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "1352664",
    },
    Case {
        what: "a class with a rest parameter",
        text: "class K { constructor(a, ...z) { this.a = a; this.z = z; this.t = new.target === K; } } let n = 0; for (let i = 0; i < 4000; i++) { const k = new K(i, 1, 2); n += k.a + k.z.length + (k.t ? 1 : 1000); } n",
        want: "8010000",
    },
    Case {
        what: "what a guard in a function with a rest parameter did not expect",
        text: "const g = (a, ...z) => { const t = a.v; return t + z.length + z[0]; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i % 700 === 699 ? { w: 1, v: 0.5 } : { v: i }, 2, 3); n",
        want: "8003507.5",
    },
    Case {
        what: "spread calls",
        text: "const g = (...z) => z.length + z[0]; const s = (...z) => g(...z); const t = (a, ...z) => Math.max(a, ...z); const u = (o, a) => o.m(1, ...a); const o = { k: 3, m(...z) { return this.k + z.length; } }; let n = 0; for (let i = 0; i < 4000; i++) n += s(i, 2, 3) + t(5, i, 7) + u(o, [1, 2]) + u(o, new Set([i])); n",
        want: "16052028",
    },
    Case {
        what: "what is spread throws, or is a hundred long",
        text: "const long = Array.from({ length: 100 }, (_, i) => i); const g = (...z) => z.length; function f(i) { try { return g(...(i % 9 ? long : i)); } catch (e) { return e instanceof TypeError ? -1 : 1e9; } } let n = 0; for (let i = 0; i < 3000; i++) n += f(i); n",
        want: "266266",
    },
    Case {
        what: "a spread call in a try block throws",
        text: "const g = (...z) => { if (z[1] % 7 === 0) throw z.length; return 1; }; function f(i) { let a = [1, i]; try { a.push(5); return g(...a); } catch (e) { return a.length * 10 + e; } } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "22304",
    },
    Case {
        what: "a handler in a loop that goes on",
        text: "function f(m) { let n = 0; for (let i = 0; i < m; i++) { let q = i; try { q *= 2; if ((i & 63) === 63) null.x; } catch { q = -1; continue; } finally { n += q; } n += 1; } return n; } f(30000)",
        want: "885952512",
    },
    Case {
        what: "a script goes through arrays in its own way from some time on: spread",
        text: "const g = (...z) => z.length * 10 + (z[0] ?? 0); const s = (...z) => g(...z); let n = 0; const old = Array.prototype[Symbol.iterator]; for (let i = 0; i < 4000; i++) { if (i === 3000) Array.prototype[Symbol.iterator] = function* () { yield 7; }; n += s(i, 2); } Array.prototype[Symbol.iterator] = old; n",
        want: "4575500",
    },
    Case {
        what: "a script goes through arrays in its own way from some time on: next",
        text: "const g = (...z) => z.length * 10 + (z[0] ?? 0); const s = (...z) => g(...z); const f = (a) => { let k = 0; for (const x of a) k += x; return k; }; const P = Object.getPrototypeOf([][Symbol.iterator]()); const old = P.next; let n = 0; for (let i = 0; i < 4000; i++) { if (i === 3000) P.next = function () { const r = old.call(this); if (!r.done) r.value += 1; return r; }; n += s(i, 2) + f([i, 1]); } P.next = old; n",
        want: "16083000",
    },
    Case {
        what: "an array with an iterator of its own, holes, and one of another class",
        text: "class A extends Array {} const g = (...z) => z.length * 100 + (z[1] === undefined ? 5 : z[1]); const own = [1, 2, 3]; own[Symbol.iterator] = function* () { yield 4; yield 6; }; const holes = [1, , 3]; const a = A.from([7, 8]); function f(x) { let k = 0; for (const v of x) k += v ?? 1000; return k + g(...x); } let n = 0; for (let i = 0; i < 4000; i++) n += f([own, holes, a, [i, 2]][i % 4]); n",
        want: "3953000",
    },
    Case {
        what: "the array grows while it is gone through",
        text: "function f(i) { const a = [i, 1]; let n = 0; for (const x of a) { n += x; if (a.length < 6) a.push(x + 1); } return n; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "24030000",
    },
    Case {
        what: "a rest parameter that is read past its end, cut and changed",
        text: "const g = (a, ...z) => { const k = z[4] === undefined ? 1 : 100; const l = z.length; z.length = 1; z[0] += a; return k + l * 10 + z.length + z[0]; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i, 1, 2, 3); n",
        want: "8130000",
    },
    Case {
        what: "a rest parameter that a closure keeps",
        text: "const g = (...z) => { const h = () => z.length + z[1]; z = z.concat([5]); return h; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i, i, 3)(); n",
        want: "8014000",
    },
    Case {
        what: "one array or another goes on from a branch",
        text: "const g = (c, ...z) => { let y = z; if (c & 1) y = [9, 8]; return y.length * 10 + y[0]; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i, i, 2, 3); n",
        want: "4116000",
    },
    Case {
        what: "a guard fails where there is only an array not made yet",
        text: "const g = (o, ...z) => { const t = z[0] + o.v; z[1].q = t; return z.length + z[1].q + t; }; let n = 0; for (let i = 0; i < 4000; i++) n += g(i % 900 === 899 ? { u: 0, v: \"x\".length } : { v: 2 }, i, {}); n",
        want: "16019992",
    },
    Case {
        what: "what is called with a spread array changes",
        text: "const fs = [(...z) => z.length, (a, b) => a * 2 + (b ?? 0), Math.max, class K {}]; function f(i, ...z) { try { return fs[i](...z); } catch (e) { return e instanceof TypeError ? -5 : 1e9; } } let n = 0; for (let i = 0; i < 6000; i++) n += f(i < 3000 ? 0 : i % 4, i, 3); n",
        want: "10129500",
    },
    Case {
        what: "the caught value has the register of something of before",
        text: "function f(i) { let a = { v: i }, b = a.v + 1; try { const t = { w: b }; if (i % 9 === 4) throw t; b += t.w; } catch ({ w }) { return w * 1000 + a.v; } finally { a.v++; } return b + a.v; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "909564888",
    },
    Case {
        what: "strings and other things are gone through",
        text: "function f(x) { let s = \"\"; for (const c of x) s += c + \".\"; return s.length; } const xs = [\"aé😀b\", new Set([1, 2]), new Map([[1, 2]]), [1, \"zz\"], new Uint8Array([5, 6])]; let n = 0; for (let i = 0; i < 5000; i++) n += f(xs[i < 2500 ? 0 : i % 5]); n",
        want: "35500",
    },
    Case {
        what: "an iterator taken apart by hand",
        text: "function f(i) { const a = [i, 2, 3]; const it = a[Symbol.iterator](); let n = it.next().value; a.push(4); for (const x of it) n += x; a.push(9); return n * 10 + (it.next().done ? 1 : 0); } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "80344000",
    },
    Case {
        what: "leaves the loop with the iterator half way, and somebody gave it a return",
        text: "const P = Object.getPrototypeOf([][Symbol.iterator]()); let c = 0; function f(a, i) { let n = 0; for (const x of a) { if (x === i) break; n += x; } return n; } let n = 0; const a = [1, 2, 3, 4, 5]; for (let i = 0; i < 4000; i++) { if (i === 3000) P.return = function () { c += this.next().value ?? 100; return {}; }; n += f(a, i % 7); } delete P.return; n + \":\" + c",
        want: "28566:16298",
    },
    Case {
        what: "a guard fails in the middle of an array",
        text: "function f(a) { let n = 0; for (const x of a) { n += x.v; } return n; } const xs = [{ v: 1 }, { v: 2 }, { v: 3 }]; const ys = [{ v: 1 }, { w: 0, v: 2.5 }, { v: \"3\" }, { v: 4 }]; let n = \"\"; let k = 0; for (let i = 0; i < 4000; i++) { const r = f(i % 1000 === 999 ? ys : xs); if (typeof r === \"string\") n += r; else k += r; } n + k",
        want: "3.5343.5343.5343.53423976",
    },
    Case {
        what: "throws in the middle of an array, which is read on by nobody",
        text: "function f(a, i) { let n = 0; try { for (const x of a) { if (x === 3 && i % 5 === 0) throw n; n += x; } } catch (e) { return e * 100; } return n; } let n = 0; for (let i = 0; i < 4000; i++) n += f([1, 2, 3, 4], i); n",
        want: "272000",
    },
    Case {
        what: "an array with holes, one that is cut, one that loses its elements to getters",
        text: "Object.defineProperty(Array.prototype, 1, { get() { return 50; }, configurable: true }); function f(a) { let n = 0; for (const x of a) { n += x ?? 7; if (x === 9) a.length = 2; } return n; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i % 2 ? [1, , 3] : [9, 4, 5, 6]); delete Array.prototype[1]; n",
        want: "134000",
    },
    Case {
        what: "loops in loops, and labels",
        text: "function f(a) { let n = 0; outer: for (const x of a) { for (const y of a) { if (y > x) continue outer; if (x + y === 7) break outer; n += x * y; } } return n; } let n = 0; for (let i = 0; i < 4000; i++) n += f([1, 2, i % 6, 4, 5]); n",
        want: "198654",
    },
    Case {
        what: "destructuring of short and long arrays, with defaults and holes",
        text: "function f(a) { const [x, , y = 5, ...z] = a; let p, q; [p, q = x] = z; return x + y * 10 + z.length * 100 + (p ?? 1000) + (q ?? 2000); } let n = 0; for (let i = 0; i < 4000; i++) n += f([[i], [i, 1], [i, 1, 2], [i, 1, 2, 3], [i, 1, undefined, 3, 4, 5]][i % 5]); n",
        want: "17274800",
    },
    Case {
        what: "two swapped in an array pattern",
        text: "function f(i) { let a = i, b = 1; [a, b] = [b, a]; return a * 2 + b; } let n = 0; for (let i = 0; i < 4000; i++) n += f(i); n",
        want: "8006000",
    },
    Case {
        what: "a loop over a rest parameter and over keys of a map",
        text: "const g = (...z) => { let s = 0; for (const x of z) s += x; return s; }; const m = new Map([[1, 2], [3, 4]]); let n = 0; for (let i = 0; i < 4000; i++) { n += g(i, 1, 2); for (const [k, v] of m) n += k * v; } n",
        want: "8066000",
    },
    Case {
        what: "a call that is the last instruction that the handler is for",
        text: "function f(g, i) { let r = 0; try { g(i); } catch { r = 10; } return r + i; } const g = (i) => { if (i % 9 === 0) throw 1; }; let n = 0; for (let i = 0; i < 4000; i++) n += f(g, i); n",
        want: "8002450",
    },
    Case {
        what: "a call that is the last instruction before another handler begins",
        text: "function f(g, i) { let r = 0; try { try { g(i); } catch (e) { r = 10 + e; } try { g(i + 1); } catch (e) { r += 100 + e; } } finally { r *= 2; } return r; } const g = (i) => { if (i % 9 === 0) throw i % 4; }; let n = 0; for (let i = 0; i < 4000; i++) n += f(g, i); n",
        want: "100364",
    },
    Case {
        what: "a guard fails before the array of a rest parameter is made",
        text: "const g = (o, b = o.v + 1, ...z) => b + z.length * 10 + (z[2] ?? 1); let n = 0; for (let i = 0; i < 4000; i++) n += g(i % 600 === 599 ? { w: 1, v: 0.5 } : { v: i }, undefined, 4, 5, i); n",
        want: "16107409",
    },
];

fn completion(text: &str, tier: Tier) -> String {
    let platform = DefaultPlatform::default();
    let mut isolate = Isolate::new(&platform, CreateParams::default());
    let executor = match tier {
        Tier::Interpreter => Executor::default(),
        Tier::Immediate => Executor::default().with_tier(j8jit::Jit::from(0)),
        Tier::Threshold => Executor::default().with_tier(j8jit::Jit::from(64)),
        Tier::Default => Executor::default().with_tier(j8jit::Jit::default()),
    };
    let cx = isolate.create_context(&Builtins);
    let r = executor.eval(&mut isolate, &cx, &Source { text, file: "jit_catches.js" }).unwrap_or_else(|e| panic!("script failed ({}): {e:?}\n{text}", tier.label()));
    isolate.enter(&cx, &executor, |a| {
        let v = a.local(&r);
        String::from(&**a.to_string(v).unwrap_or_else(|e| panic!("ToString failed ({}): {e:?}\n{text}", tier.label())))
    })
}

#[test]
fn handlers_iterators_and_rest_parameters_do_as_in_the_interpreter() {
    for case in CASES {
        for tier in [Tier::Interpreter, Tier::Immediate, Tier::Threshold, Tier::Default] {
            assert_eq!(completion(case.text, tier), case.want, "{} ({}): {}", case.what, tier.label(), case.text);
        }
    }
}
