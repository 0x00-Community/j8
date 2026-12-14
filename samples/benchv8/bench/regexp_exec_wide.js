// exec of a global regex at many places of a long text that is not all ASCII: each call should read the text where it
// is, not convert all of it
let text = '';
for (let i = 0; i < 3000; i++) text += 'naïve key' + i + '=välue' + i + '; ';
const re = /(\w+)=([^;]+)/g;
let n = 0;
for (let i = 0; i < 20000; i++) {
  re.lastIndex = (i * 131) % (text.length - 40);
  const m = re.exec(text);
  if (m) n += m.index + m[2].length;
}
n;
