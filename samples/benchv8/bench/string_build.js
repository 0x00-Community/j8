// Building a long string that is not all ASCII with += (each append must not copy what came before)
const pieces = [];
for (let i = 0; i < 64; i++) pieces.push(i % 2 ? 'piece ' + i : 'ü€ ' + i);
let s = 'é';
for (let i = 0; i < 200000; i++) s += pieces[i & 63];
let n = 0;
for (let i = 0; i < s.length; i += 4099) n += s.charCodeAt(i);
n + s.length;
