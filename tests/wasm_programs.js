(() => {
const N = 1500, out = []; let acc = 0n
let seed = 12345
const R = n => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return ((seed >>> 8) % n) }
const P = a => a[R(a.length)]
const uleb = n => { const r = []; do { let b = n & 127; n >>>= 7; r.push(n ? b | 128 : b) } while (n); return r }
const sleb = v => { v = BigInt(v); const r = []; for (;;) { const b = Number(v & 127n); v >>= 7n; if ((v === 0n && !(b & 64)) || (v === -1n && (b & 64))) { r.push(b); return r } r.push(b | 128) } }
const I = [0, 1, -1, 2, 3, 7, 8, 31, 32, 33, 255, 256, 65535, -128, 2147483647, -2147483648, 1000003, 12]
const L = [0n, 1n, -1n, 2n, 7n, 63n, 64n, 255n, 2147483647n, -2147483648n, 4294967296n, 9223372036854775807n, -9223372036854775808n, 77777777777n]
// locals: 0-4 i32, 5-9 i64, 10 counter
let depth = 0, labels = [], counter = 0
const i32 = d => {
  if (d <= 0) return R(3) ? [0x20, R(5)] : [0x41, ...sleb(R(4) ? P(I) : (R(65536) << R(17)) | 0)]
  switch (R(13)) {
    case 0: case 1: case 2: case 3: return [...i32(d - 1), ...i32(R(2) ? 0 : d - 1), P([0x6a, 0x6a, 0x6b, 0x6c, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78])]
    case 4: return [...i32(d - 1), ...i32(R(2) ? 0 : d - 1), 0x46 + R(10)]
    case 5: return [...i64(d - 1), ...i64(R(2) ? 0 : d - 1), 0x51 + R(10)]
    case 6: return [...i32(d - 1), P([0x45, 0x67, 0x68, 0x69, 0xc0, 0xc1])]
    case 7: return [...i64(d - 1), P([0x50, 0xa7])]
    case 8: return [...i32(d - 1), ...i32(0), ...i32(0), 0x1b]
    case 9: case 10: return [...addr(d - 1), P([0x28, 0x28, 0x28, 0x2c, 0x2d, 0x2e, 0x2f]), 0, ...uleb(P([0, 4, 8, 100, 1000]))]
    case 11: return [...i32(d - 1), 0x22, R(5)]
    default: return R(2) ? [0x23, 0] : [0x41, ...sleb(R(4000)), 0x28, 0, ...uleb(R(200))]
  }
}
const addr = d => R(3) ? [...i32(d), 0x41, ...sleb(P([4095, 4092, 1023])), 0x71] : [0x41, 16, 0x28, 0, ...uleb(4 * R(50)), 0x41, ...sleb(8191), 0x71]
const i64 = d => {
  if (d <= 0) return R(3) ? [0x20, 5 + R(5)] : [0x42, ...sleb(R(4) ? P(L) : BigInt(R(65536)) << BigInt(R(48)))]
  switch (R(9)) {
    case 0: case 1: case 2: case 3: return [...i64(d - 1), ...i64(R(2) ? 0 : d - 1), P([0x7c, 0x7c, 0x7d, 0x7e, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a])]
    case 4: return [...i32(d - 1), P([0xac, 0xad])]
    case 5: return [...i64(d - 1), P([0x79, 0x7a, 0x7b, 0xc2, 0xc3, 0xc4])]
    case 6: return [...i64(d - 1), ...i64(0), ...i32(0), 0x1b]
    case 7: return [...addr(d - 1), P([0x29, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35]), 0, ...uleb(P([0, 4, 8, 100]))]
    default: return [...i64(d - 1), 0x22, 5 + R(5)]
  }
}
const some = (d, n) => { const r = []; for (let k = 1 + R(n); k--;) r.push(...stmt(d)); return r }
const cond = d => R(3) ? i32(d) : R(2) ? [...i32(0), ...i32(0), 0x46 + R(10)] : [...i32(0), 0x41, ...sleb(1 << R(20)), 0x71]
const stmt = d => {
  switch (R(d > 0 ? 14 : 8)) {
    case 0: case 1: return [...i32(R(3)), 0x21, R(5)]
    case 2: return [...i64(R(3)), 0x21, 5 + R(5)]
    case 3: return [...addr(R(2)), ...i32(R(2)), P([0x36, 0x36, 0x3a, 0x3b]), 0, ...uleb(P([0, 4, 12, 300]))]
    case 4: return [...addr(R(2)), ...i64(R(2)), P([0x37, 0x3c, 0x3d, 0x3e]), 0, ...uleb(P([0, 4, 12, 300]))]
    case 5: return [0x20, R(5), 0x21, R(5), 0x20, R(5), 0x21, R(5)]
    case 6: return [...i32(1), 0x24, 0]
    case 7: return [...i32(0), ...i32(1), ...i64(1), 0x10, 0, 0x21, 5 + R(5)]
    case 8: case 9: { const c = cond(1); depth++; labels.push(depth); const a = some(d - 1, 3), b = R(2) ? [0x05, ...some(d - 1, 3)] : []; labels.pop(); depth--; return [...c, 0x04, 0x40, ...a, ...b, 0x0b] }
    case 10: { depth++; const a = some(d - 1, 3), c = cond(1), b = some(d - 1, 3); depth--; return [0x02, 0x40, ...a, ...c, 0x0d, 0, ...b, 0x0b] }
    case 11: case 12: {
      const k = 10 + counter++ % 6, b = some(d - 1, 3)
      counter--
      const n = 2 + R(6)
      if (used.has(k)) return b
      used.add(k); const body = some(d - 1, 3); used.delete(k)
      return [0x41, n, 0x21, k, 0x03, 0x40, ...body, 0x20, k, 0x41, ...sleb(-1), 0x6a, 0x22, k, ...(R(3) ? [0x0d, 0] : [0x04, 0x40, 0x0c, 1, 0x0b]), 0x0b]
    }
    default: { const x = i32(1), a = some(d - 1, 2), b = some(d - 1, 2); return [0x02, 0x40, 0x02, 0x40, 0x02, 0x40, ...x, 0x41, 3, 0x71, 0x0e, 2, 0, 1, 2, 0x0b, ...a, ...(R(2) ? [0x0c, 1] : []), 0x0b, ...b, 0x0b] }
  }
}
const used = new Set()
const sec = (id, b) => [id, ...uleb(b.length), ...b]
const func = b => { const c = [2, 3, 0x7f, 3, 0x7e, ...b]; return c }
for (let t = 0; t < N; t++) {
  counter = R(6)
  // helper (i32,i32,i64)->i64 ; main (i32 x5, i64 x5)->i64
  const h = [0, 0x20, 0, 0x20, 1, P([0x6a, 0x6b, 0x73]), ...(R(2) ? [0xac] : [0xad]), 0x20, 2, P([0x7c, 0x85, 0x8a]), 0x0b]
  const m = [1, 6, 0x7f, ...some(3, 8), ...[0, 1, 2, 3, 4].flatMap(k => [0x20, k, 0xad]), ...[5, 6, 7, 8, 9].flatMap(k => [0x20, k]), ...Array(9).fill(0).flatMap((_, k) => [P([0x7c, 0x85, 0x7d])]), 0x23, 0, 0xac, 0x85, 0x0b]
  const bytes = new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
    ...sec(1, [2, 0x60, 3, 0x7f, 0x7f, 0x7e, 1, 0x7e, 0x60, 10, 0x7f, 0x7f, 0x7f, 0x7f, 0x7f, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 1, 0x7e]),
    ...sec(3, [2, 0, 1]), ...sec(5, [1, 0, 1]), ...sec(6, [1, 0x7f, 1, 0x41, 5, 0x0b]),
    ...sec(7, [2, 1, 0x66, 0, 1, 1, 0x6d, 2, 0]), ...sec(10, [2, ...uleb(h.length), ...h, ...uleb(m.length), ...m])])
  let r
  try {
    const { f, m: mem } = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports
    const view = new Uint32Array(mem.buffer); for (let k = 0; k < 2400; k++) view[k] = Math.imul(k + t, 2654435761)
    r = f(t, -t, 5, 1 << (t % 32), -7, 1n, -1n, BigInt(t) << 33n, 3n, -9n)
    let s = 0; for (let k = 0; k < 4000; k++) s = Math.imul(s ^ view[k], 16777619); r ^= BigInt(s)
  } catch (e) { r = BigInt.asIntN(64, BigInt(String(e.name).length * 1000 + t)); if (e.name === 'CompileError') out.push(t + ' ' + e.message.slice(0, 80)) }
  acc = BigInt.asIntN(64, acc * 31n + r)
  if (t % 50 === 49) out.push(t + ' ' + acc)
}
return out.join('\n')
})()
