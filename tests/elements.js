// Reading and writing the elements of typed arrays, and rounding: the numbers each kind makes of what it is given, at every place
// there is and is not
const lines = [];
const show = (x) => (Object.is(x, -0) ? '-0' : typeof x === 'bigint' ? `${x}n` : String(x));
const values = [0, -0, 1, -1, 0.5, 1.5, 2.5, -0.5, 127, 128, 254.5, 255, 255.5, 256, -129, 32768, 65535, 65536, 65504, 65520, 2147483648, 4294967295, 4294967296, 4294967301.7,
  9007199254740991, 9007199254740992, 18014398509481990, -9007199254740993, 1e21, 1e308, 5e-324, 6e-8, 0.1, NaN, Infinity, -Infinity];
const kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
for (const Kind of kinds) {
  const array = new Kind(3), got = [];
  for (const value of values) {
    array[1] = value;
    got.push(show(array[1]));
  }
  lines.push(`${Kind.name} ${got.join(' ')} | ${show(array[0])} ${show(array[2])}`);
}
for (const Kind of [...kinds, BigInt64Array]) {
  const big = Kind === BigInt64Array, buffer = new ArrayBuffer(64, { maxByteLength: 128 });
  const fixed = new Kind(buffer, 8, 2), follows = new Kind(buffer, 8), got = [];
  const places = [0, 1, 2, -1, 0.5, -0, 6, 7, 1e10, 4294967295, NaN, '1', '-0', 'x'];
  const all = (view) => places.map((at) => show(view[at])).join(' ');
  for (const view of [fixed, follows]) for (const at of places) view[at] = big ? 7n : 7;
  got.push(all(fixed), all(follows));
  buffer.resize(12);
  got.push(all(fixed), all(follows));
  fixed[0] = follows[0] = big ? 9n : 9;
  buffer.resize(128);
  got.push(all(fixed), all(follows), follows.length);
  const moved = buffer.transfer();
  fixed[0] = follows[1] = big ? 9n : 9;
  got.push(all(fixed), all(follows), new Uint8Array(moved).join(''));
  lines.push(`${Kind.name} ${got.join(' | ')}`);
}
{
  const array = new Float32Array(2), order = [];
  array[{ toString() { order.push('key'); return '1'; } }] = { valueOf() { order.push('value'); return 3; } };
  array[5] = { valueOf() { order.push('beyond'); return 3; } };
  array[0] = '4';
  array[1] += true;
  lines.push(`${order} ${array}`);
  try { array[0] = 1n; } catch (e) { lines.push(e.name); }
  try { new BigInt64Array(1)[0] = 1; } catch (e) { lines.push(e.name); }
}
{
  const bits = new BigUint64Array([0xfffc000000000001n, 0x7ff0000000000001n, 0xffffffffffffffffn]), floats = new Float64Array(bits.buffer);
  lines.push([0, 1, 2].map((i) => `${typeof floats[i]} ${floats[i]}`).join());
}
{
  const shared = new Int32Array(new SharedArrayBuffer(8));
  shared[1] = 5.9;
  lines.push(`${shared}`);
}
const edges = [0, -0, 0.5, -0.5, 0.49999999999999994, -0.2, -1.5, 1.5, 2.5, -2.5, 4503599627370495.5, -4503599627370495.5, 4503599627370497, 1e300, -5e-324, NaN, Infinity, -Infinity];
for (const name of ['trunc', 'floor', 'ceil', 'round']) lines.push(`${name} ${edges.map((x) => show(Math[name](x))).join(' ')}`);
lines.join('\n');
