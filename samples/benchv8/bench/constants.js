// String constants of many functions, each loaded again and again
const source = [];
for (let i = 0; i < 2000; i++) source.push(`function f${i}() { return 'value number ${i} of the benchmark'; }`);
source.push(`return [${Array.from({ length: 2000 }, (_, i) => `f${i}`).join(', ')}];`);
const functions = new Function(source.join('\n'))();
let t = 0;
for (let round = 0; round < 500; round++) for (let i = 0; i < 2000; i++) t += functions[i]().length;
t;
