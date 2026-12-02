// `for…of` over generators, maps, sets, strings and iterators closed by `break` or failing in
// `next`, stepped from compiled code.
function* gen(n) { for (let i = 0; i < n; i++) yield i * 2; }
const map = new Map(); for (let i = 0; i < 16; i++) map.set("k" + i, i);
const set = new Set(); for (let i = 0; i < 16; i++) set.add(i * 3);
let returned = 0, thrown = 0;
const closing = {
  [Symbol.iterator]() { let i = 0; return { next() { return { value: i++, done: i > 10 }; }, return() { returned++; return {}; } }; }
};
const throwing = {
  [Symbol.iterator]() { let i = 0; return { next() { if (i++ == 3) throw new Error("no"); return { value: i, done: false }; }, return() { returned += 1000; return {}; } }; }
};
let total = 0;
for (let r = 0; r < 3000; r++) {
  for (const x of gen(12)) total += x;
  for (const [k, v] of map) total += v + k.length;
  for (const v of set) total += v;
  for (const ch of "abc") total += ch.charCodeAt(0);
  for (const v of closing) { if (v == 4) break; total += v; }
  try { for (const v of throwing) total += v; } catch (e) { thrown++; }
  for (const { a, b } of [{ a: 1, b: 2 }, { a: 3, b: 4 }]) total += a * b;
}
print("for-of-kinds " + total + " returned " + returned + " thrown " + thrown);
