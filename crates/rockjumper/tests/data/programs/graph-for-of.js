// `for…of` in compiled code over arrays, strings, maps, generators and custom iterators, with
// `return` on `break` and throws.
function sumArray(a) { let s = 0; for (const x of a) s += x; return s; }
function codes(s) { let h = 0; for (const c of s) h = (h * 31 + c.charCodeAt(0)) | 0; return h; }
function mapped(m) { let s = 0; for (const [k, v] of m) s += k * v; return s; }
function* gen(n) { for (let i = 0; i < n; i++) yield i * 2; }
let closes = 0;
function custom(n, failAt) {
  let i = 0;
  return { [Symbol.iterator]() { return this; },
           next() { if (i === failAt) throw new Error("next"); return { value: i, done: i++ >= n }; },
           return() { closes++; return {}; } };
}
function early(it, stop) { let s = 0; for (const x of it) { if (x === stop) break; s += x; } return s; }
function thrower(it) { let s = 0; try { for (const x of it) { if (x === 3) throw new TypeError("body"); s += x; } } catch (e) { s += 100; } return s; }
function nextThrows(it) { try { for (const x of it) {} } catch (e) { return 7; } return 0; }
const arr = Array.from({ length: 50 }, (_, i) => i), m = new Map([[1, 2], [3, 4], [5, 6]]);
let t = 0;
for (let r = 0; r < 3000; r++) {
  t += sumArray(arr) + codes("héllo wörld " + (r & 7)) + mapped(m) + sumArray(gen(10));
  t += early(custom(10, -1), 4) + thrower(custom(10, -1)) + nextThrows(custom(10, 2));
}
print(t, closes);
// And a loop entered while it runs, the iterator triple comes from the interpreter's frame.
function once(list) { let big = 0; for (const x of list) { big += x & 255; if (x === 150000) big += 1; } return big; }
print(once(Array.from({ length: 200000 }, (_, i) => i)));
