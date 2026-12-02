// `for…of` over maps and sets in plain functions, destructured, and in generators yielding between
// steps.
const maps = [], sets = [];
for (let i = 0; i < 64; i++) {
  const map = new Map(), set = new Set();
  for (let j = 0; j < (i % 7) + 1; j++) { map.set("k" + j, j * i); set.add(j + i); }
  maps.push(map); sets.push(set);
}
function sumEntries(map) { let s = 0; for (const [key, value] of map) s += key.length + value; return s; }
function sumValues(set) { let s = 0; for (const value of set) s += value; return s; }
function* listing(map) { for (const [key, value] of map) yield value + key.length; }
function* members(set) { for (const value of set) yield value; }
function round() {
  let s = 0;
  for (const map of maps) { s += sumEntries(map); for (const value of listing(map)) s += value; }
  for (const set of sets) { s += sumValues(set); for (const value of members(set)) s -= value; }
  return s;
}
let total = 0;
for (let r = 0; r < 20000; r++) total += round();
print("collection-for-of " + total);
