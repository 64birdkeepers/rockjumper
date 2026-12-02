// A global match of a literal counted over views of one long string and over wide text, each count
// the search's.
let text = "";
for (let i = 0; i < 3000; i++) text += "line " + i + (i % 7 === 0 ? " abab\n" : "\n") + (i % 11 === 0 ? "☃" : "");
text = text + "";
const needles = [/\n/g, /ab/g, /aba/g, /\u2603/g, /ne /g, /li/yg];
function count(s, re) { const m = s.match(re); return m ? m.length + m[m.length - 1].length : 0; }
function slow(s, re) { let n = 0, last = ""; const r = new RegExp(re.source, "g"); let m; while ((m = r.exec(s))) { n++; last = m[0]; } return n ? n + last.length : 0; }
let acc = 0, agree = 0;
let at = 0;
for (let k = 0; k < 4000; k++) {
  // mostly growing, sometimes shrinking or moved, as a backtracking parser's positions do
  at = k % 13 === 0 ? (at * 7) % text.length : k % 17 === 0 ? at >> 1 : Math.min(text.length, at + 37 + (k % 5));
  const from = k % 29 === 0 ? 3 : 0;
  const view = text.substring(from, Math.max(from, at));
  for (const re of needles) {
    const c = count(view, re);
    acc = (acc + c) | 0;
    if (k % 97 === 0 && c === slow(view, re)) agree++;
  }
  if (k % 500 === 0) { const junk = []; for (let j = 0; j < 20000; j++) junk.push({ j }); acc = (acc + junk.length) | 0; }
}
print(acc, agree);
