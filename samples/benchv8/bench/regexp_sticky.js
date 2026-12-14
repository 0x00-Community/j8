// A wikitext tokenizer: sticky regexes tried at each position of a long text. The rules for rare markup find
// nothing there, and a sticky regex must give up at once instead of searching the rest of the text.
let text = '';
for (let i = 0; i < 2000; i++) text += 'plain words ' + i + ' [[link ' + i + ']] {{field}} ';
const rules = [
  /<<([^>\s]+)(?:\s*)((?:[^>]|(?:>(?!>)))*)>>/y,
  /\{\{\{([\s\S]+?)\}\}\}/y,
  /'''([\s\S]*?)'''/y,
  /\[\[([^\]]+)\]\]/y,
  /\{\{([^}]+)\}\}/y,
  /\d+/y,
  /[a-z]+/y,
  /\s+/y,
];
let pos = 0;
let n = 0;
while (pos < text.length) {
  let hit = false;
  for (const re of rules) {
    re.lastIndex = pos;
    const m = re.exec(text);
    if (m) {
      pos = re.lastIndex;
      n += m[0].length;
      hit = true;
      break;
    }
  }
  if (!hit) pos++;
}
n;
