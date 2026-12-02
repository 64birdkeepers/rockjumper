// The eight array callback methods over holes, sparse and array-like receivers, mutation,
// exceptions, species and re-entrant loops.
const out = [];
function log(x) { out.push(typeof x === "object" && x !== null ? JSON.stringify(x) : String(x)); }
function run(round) {
  const a = [1, 2, 3, 4, 5, 6, 7, 8];
  const h = [1, , 3, , 5]; // holes
  const s = []; s[3] = "x"; s[10] = "y"; // sparse-ish
  const o = { length: 3, 0: "a", 1: "b", 2: "c" }; // array-like
  const nested = [[1, 2], [3, 4]];
  let sum = 0;
  a.forEach((x, i, arr) => { sum += x * i + arr.length; });
  log(sum);
  log(a.map((x) => x * 2));
  log(a.map((x, i) => (i % 2 ? undefined : x)));
  log(a.filter((x) => x & 1));
  log(a.filter((x) => x > 100));
  log(a.reduce((acc, x) => acc + x, 10));
  log(a.reduce((acc, x) => acc + x));
  log(a.reduce((acc, x, i) => acc + x * i, ""));
  log(a.some((x) => x > 7)); log(a.some((x) => x > 8));
  log(a.every((x) => x > 0)); log(a.every((x) => x > 1));
  log(a.find((x) => x > 4)); log(a.find((x) => x > 9));
  log(a.findIndex((x) => x > 4)); log(a.findIndex((x) => x > 9));
  // holes are skipped, and their indexes are not visited
  let seen = []; h.forEach((x, i) => seen.push(i + ":" + x)); log(seen);
  log(h.map((x) => x + 1)); log(h.filter(() => true)); log(h.reduce((acc, x) => acc + x));
  log(h.some((x) => x === undefined)); log(h.every((x) => x !== undefined)); log(h.find((x) => x > 2)); log(h.findIndex((x) => x > 2));
  seen = []; s.forEach((x, i) => seen.push(i + x)); log(seen);
  // an array-like through call, not an array, the ordinary path
  log(Array.prototype.map.call(o, (x) => x + x));
  log(Array.prototype.reduce.call(o, (acc, x) => acc + x));
  // thisArg
  const ctx = { k: 3 };
  log(a.map(function (x) { return x * this.k; }, ctx));
  log(a.filter(function (x) { return x > this.k; }, ctx));
  log(a.find(function (x) { return x > this.k; }, ctx));
  // the callback writes its parameters, and reads the third
  log(a.filter((x) => { x = 0; return true; }));
  log(a.find((x) => { x = 99; return x === 99; }));
  // mutation during iteration, push (length fixed at start), pop (past the end skipped), holes made
  const m = [1, 2, 3]; const got = []; m.forEach((x, i) => { got.push(x); if (i === 0) m.push(9); }); log(got); log(m);
  const p = [1, 2, 3, 4]; const got2 = []; p.forEach((x) => { got2.push(x); p.pop(); }); log(got2);
  const d = [1, 2, 3, 4]; const got3 = []; d.forEach((x, i) => { got3.push(x); delete d[i + 1]; }); log(got3);
  // the array's kind changes under the loop, ints become doubles, then strings
  const k = [1, 2, 3, 4]; const got4 = []; k.forEach((x, i) => { got4.push(x); k[i + 1] = i === 1 ? "s" : x + 0.5; }); log(got4);
  // a prototype element behind a hole
  Array.prototype[1] = "proto"; const ph = [0, , 2]; const got5 = []; ph.forEach((x) => got5.push(x)); log(got5); log(ph.map((x) => x)); delete Array.prototype[1];
  // exceptions propagate, and the accumulator so far is not lost to the next call
  try { a.forEach((x) => { if (x === 3) throw new Error("at " + x); }); } catch (e) { log(e.message); }
  try { [].reduce((a, b) => a + b); } catch (e) { log(e.constructor.name); }
  try { a.map(5); } catch (e) { log(e.constructor.name); }
  // species, a subclass makes a subclass
  class MyArray extends Array {}
  const my = MyArray.from([1, 2, 3]);
  log(my.map((x) => x + 1) instanceof MyArray); log(my.filter((x) => x > 1) instanceof MyArray);
  // nested loops and reentrancy
  log(nested.map((row) => row.map((x) => x * round)));
  log(a.reduce((acc, x) => acc + a.filter((y) => y < x).length, 0));
  // large arrays with doubles and objects
  const big = []; for (let i = 0; i < 300; i++) big.push(i % 7 === 0 ? { v: i } : i * 1.5);
  log(big.filter((x) => typeof x === "object").length); log(big.reduce((acc, x) => acc + (typeof x === "number" ? x : x.v), 0));
  log(big.findIndex((x) => typeof x === "object" && x.v > 200));
  // frozen result for map is not possible, but a getter on Array.prototype.constructor is
  // observable once
  return out.length;
}
let total = 0;
for (let round = 0; round < 40; round++) total += run(round);
print(out.join("\n"));
print("array-callbacks " + total + " " + out.length);
