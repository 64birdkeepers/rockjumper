// Reads of arrays with holes and past their ends, answered `undefined` in compiled code while no
// prototype has an element, and then one does, part-way through, and the answer is its element.
function bucketSum(table, n) {
  let s = 0;
  for (let i = 0; i < n; i++) { const v = table[i]; s += v === undefined ? 1 : v; }
  return s + (table[-1] === undefined ? 2 : 3);
}
const table = new Array(64);
for (let i = 0; i < 64; i += 3) table[i] = i;
let t = 0;
for (let r = 0; r < 3000; r++) {
  t += bucketSum(table, 80);
  if (r === 2000) Array.prototype[70] = 1000;
  if (r === 2500) Object.prototype[5] = 7;
}
print(t);
