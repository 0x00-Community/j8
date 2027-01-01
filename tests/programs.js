// Random programs over property caches, operators, scopes, calls and switches: each step folds what it gave into a number.
const run = (seed) => {
  const rnd = n => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
  const pick = a => a[rnd(a.length)];
  let h = 0, bad = 0; const lines = [];
  const str = v => { try { return typeof v === 'object' && v ? (Array.isArray(v) ? '[' + v.map(str) + ']' : 'O') : typeof v === 'function' ? 'F' : Object.is(v, -0) ? '-0' : typeof v + String(v) } catch (e) { return 'E' + e.name } };
  const mix = v => { const s = str(v); for (let i = 0; i < s.length; i++) h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0; };
  const NAMES = ['kind', 'flags', 'a', 'b', 'length', 'size', 'pop', 'name', 'x1', 'toString', 'constructor', 'NaN'];
  const fn = (args, body) => new Function(...args, body);
  const sites = [];
  for (let i = 0; i < 24; i++) { const n = pick(NAMES); sites.push([n, fn(['o'], `return o.${n}`), fn(['o', 'v'], `o.${n} = v; return o.${n}`), fn(['o', 'v'], `'use strict'; o.${n} = v; return o.${n}`), fn(['o', 'i'], 'return o[i]'), fn(['o', 'i', 'v'], 'o[i] = v; return o[i]'), fn(['o'], `return typeof o.${n}`), fn(['o'], `delete o.${n}; return o.${n}`)]); }
  class A { constructor() { this.kind = 1; this.flags = 2 } get size() { return 7 } name() { return 'A' } }
  class B extends A { constructor() { super(); this.b = 3 } get flags2() { return 1 } pop() { return 'B' } }
  class C { a = 1; kind = 5; static length = 9; set x1(v) { this.y = v } }
  function F(k) { this.kind = k; if (k & 1) this.a = k; if (k & 2) this.b = k }
  F.prototype = Object.create({ flags: 'pf', x1: 'px' }); F.prototype.constructor = F;
  const pool = [];
  const make = () => { switch (rnd(18)) {
    case 0: return {}; case 1: return { kind: rnd(9) }; case 2: return { a: 1, kind: 2 }; case 3: return { kind: 3, a: 1, flags: 0 }; case 4: return new A; case 5: return new B; case 6: return new C; case 7: return new F(rnd(4));
    case 8: return [1, 2, 3].slice(rnd(3)); case 9: return 'str' + rnd(3); case 10: return new Uint8Array(rnd(4)); case 11: return Object.create(null); case 12: { const o = {}; for (let i = 0; i < 70; i++) o['k' + i] = i; o.kind = 'd'; delete o.k3; return o }
    case 13: return Object.create(pool.length ? Object(pick(pool)) : null); case 14: return function kind2(a, b) { }; case 15: return new Map([[1, 2]]); case 16: return Object.freeze({ kind: 1, flags: 4 }); case 17: return new String('boxed') } };
  for (let i = 0; i < 30; i++) pool.push(make());
  const VALS = [0, 1, -0, NaN, '', 'a', '1', null, undefined, true, false, 1n, 0n, Symbol.iterator, [], [1], {}, 'NaN', 2 ** 31, -1, 0.5];
  for (let r = 0; r < 6000; r++) {
    const s = pick(sites), i = rnd(pool.length), o = pool[i]; let v = pick(VALS); if (v === 2147483648 && Array.isArray(o)) v = 6;
    try {
      switch (rnd(16)) {
        case 0: case 1: case 2: case 3: mix(s[1](o)); break;
        case 4: mix(s[2](o, v)); break;
        case 5: mix(s[3](o, v)); break;
        case 6: mix(s[4](o, pick([0, 1, 2, 5, -1, 0.5, '0', 'kind', 'length', v]))); break;
        case 7: mix(s[5](o, pick([0, 1, 2, 5, 'kind', 'a']), v)); break;
        case 8: mix(s[6](o)); break;
        case 9: if (rnd(4) === 0) mix(s[7](o)); break;
        case 10: pool[i] = make(); break;
        case 11: if (rnd(6) === 0) { const p = pick([A.prototype, B.prototype, C.prototype, F.prototype, Object.getPrototypeOf(F.prototype)]), n = pick(NAMES.slice(0, 9)); if (rnd(3)) p[n] = rnd(5); else if (rnd(2)) Object.defineProperty(p, n, { get() { return 'g' + this.kind }, set(q) { this.zz = q }, configurable: true, enumerable: true }); else delete p[n]; } break;
        case 12: if (rnd(5) === 0 && typeof o === 'object') { Object.setPrototypeOf(o, pick([A.prototype, null, Array.prototype, F.prototype])); } break;
        case 13: if (Array.isArray(o)) { mix(pick([() => o.pop(), () => o.push(v), () => o.shift(), () => o.length, () => { delete o[o.length - 1]; return o.length }, () => { delete o[0]; return o.length + String(0 in o) }, () => (o.length = rnd(5), o.length), () => o.pop(o.length)])()); mix(o); mix(Object.keys(o).join()) } break;
        case 14: if (rnd(9) === 0 && !ArrayBuffer.isView(o)) pick([Object.freeze, Object.seal, Object.preventExtensions])(o); break;
        case 15: mix(Object.keys(o).join()); break;
      }
    } catch (e) { mix(e.name) }
    if (r % 300 === 0) lines.push(r + ' ' + h);
  }
  // operators
  const ops = ['==', '!=', '===', '!==', '<', '>=', '&', '|', '^'], un = ['!', '~', '-', '+', 'typeof ', '!!', 'void '];
  for (const op of ops) { const f = fn(['a', 'b'], `return a ${op} b`), g = fn(['a', 'b'], `if (a ${op} b) return 1; return 2`), k = fn(['a', 'b'], `let n = 0; while (n < 3 && !(a ${op} b)) n++; return n`); for (const a of VALS) for (const b of VALS) for (const q of [f, g, k]) try { mix(q(a, b)) } catch (e) { mix(e.name) } }
  for (const op of un) { const f = fn(['a'], `return ${op}a`), g = fn(['a'], `return ${op}a ? 1 : 2`); for (const a of VALS) for (const q of [f, g]) try { mix(q(a)) } catch (e) { mix(e.name) } }
  for (const c of ['a == null', 'a != null', 'a === null', 'a !== null', 'a === undefined', 'a !== undefined', 'a ?? 7', 'a?.b', 'a?.[0]', 'a?.b.c', 'a ||= 3', 'a &&= 3', 'a ??= 3', 'a++', '--a', 'a % 3', 'a << 2', 'a >>> 1', 'a ** 2', '`${a}`']) { const f = fn(['a'], `return ${c}`), g = fn(['a'], `return (${c}) ? 'y' : 'n'`); for (const a of VALS) for (const q of [f, g]) try { mix(q(a)) } catch (e) { mix(e.name) } }
  lines.push('ops ' + h);
  // contexts and calls
  for (let r = 0; r < 40; r++) {
    const d = 1 + rnd(5), n = rnd(9); let body = `let v0 = p;`; for (let i = 1; i <= d; i++) body += `{ let v${i} = v${i - 1} + ${rnd(9)}; fs.push(() => { v${rnd(i + 1)} += ${rnd(5)}; return [${[...Array(i + 1).keys()].map(q => 'v' + q)}].join() });`;
    body += `f(${[...Array(n).keys()].map(q => 'v' + q % (d + 1))});` + '}'.repeat(d);
    const fs = [], got = []; const f = pick([(...a) => got.push(a.join()), function (a, b, c, e, g) { got.push([a, b, c, e, g, arguments.length].join()) }, function () { 'use strict'; got.push(String(this)) }]);
    fn(['p', 'fs', 'f'], body)(rnd(100), fs, f); for (const q of fs) mix(q()); for (const q of fs) mix(q()); mix(got.join());
    const o = { m: f, k: Math.max, j: [].concat }; mix(fn(['o'], `return [o.m(${[...Array(n).keys()]}), o.k(${[...Array(n).keys()]}), o.k(${[...Array(rnd(9)).keys()]})]`)(o)); mix(got.join());
  }
  // switches
  for (let r = 0; r < 60; r++) {
    let body = 'let r = ""; switch (x) {'; const n = 1 + rnd(16), base = pick([0, -5, 40, 1000, 2 ** 31 - 9, -(2 ** 31)]), wide = pick([1, 3, 40]); let dflt = rnd(n * 2);
    for (let i = 0; i < n; i++) { if (i === dflt) body += `default: r += "d"; ${rnd(2) ? 'break;' : ''}`; const t = rnd(12); body += `case ${t === 0 ? '"' + rnd(9) + '"' : t === 1 ? 'x' + rnd(3) : t === 2 ? rnd(9) / 2 : base + rnd(n * wide)}: r += "${i}"; ${rnd(3) ? 'break;' : ''}`; }
    const f = fn(['x', 'x0', 'x1', 'x2'], body + '} return r'); for (const v of [...VALS, '3', 2.5]) mix(f(v, 1, 'a', null)); for (let i = -2; i < n * wide + 2; i += wide > 5 ? 1 + rnd(5) : 1) mix(f(base + i, base, base + 3, 0));
  }
  lines.push('end ' + h);
  return lines.join('\n');
};
[...Array(16).keys()].map((seed) => run(seed + 1)).join('\n');
