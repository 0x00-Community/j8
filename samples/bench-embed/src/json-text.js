const plain = "Mixed UTF-8 ABCDEFGH多字🙂 cafe! ".repeat(32);
const escaped = ("Mixed UTF-8 ABCDEFGH多字🙂\n cafe!\\" + '"').repeat(31);
const data = Array.from({ length: 120 }, (_, id) => ({ id, plain, escaped }));
let total = 0;
for (let i = 0; i < 20; i++) {
  const got = JSON.parse(JSON.stringify(data));
  total += got.length + got[0].plain.length + got[119].escaped.length;
}
total;
