// `push` in compiled code through growths, kind changes, frozen, named, sparse arrays and an
// element on the prototype.
"use strict";
function fill(n, extra) {
  const a = [];
  for (let i = 0; i < n; i++) a.push(i);
  a.push(extra);
  return a.length + a[n] + (a[3] | 0);
}
function onto(a, v) { return a.push(v); }
let t = 0, caught = 0;
for (let r = 0; r < 2000; r++) {
  t += fill(50 + (r & 7), r & 1 ? 0.5 : r);
  const named = [1, 2]; named.tag = 1; t += onto(named, r);
  const sparse = []; sparse[100000] = 1; t += onto(sparse, r);
  try { onto(Object.freeze([1]), r); } catch (e) { caught++; }
  if (r === 1500) Object.defineProperty(Array.prototype, 60, { set(v) { t += 1000; }, configurable: true });
}
print(t, caught);
// And `pop`, to empty and past, a hole at the end, and a frozen array.
function drain(a) { let s = 0, v; while ((v = a.pop()) !== undefined) s += v; return s + (a.pop() === undefined ? 1 : 0) + a.length; }
let u = 0, w = 0;
for (let r = 0; r < 3000; r++) {
  u += drain([1, 2, 3, r]);
  const holey = [1, 2, , ]; holey.length = 4; u += (holey.pop() === undefined ? 5 : 6) + holey.length;
  try { Object.freeze([1, 2]).pop(); } catch (e) { w++; }
}
print(u, w);
