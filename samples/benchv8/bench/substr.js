// substr and codePointAt at many places of a long string: each call should read only what it returns
let text = '';
for (let i = 0; i < 4000; i++) text += '<<macro param:"value ' + i + '" other:[[link here]]>> é text\n';
let n = 0;
for (let i = 0; i < 100000; i++) {
  const at = (i * 37) % (text.length - 10);
  n += text.substr(at, 10).length + text.codePointAt(at);
}
n;
