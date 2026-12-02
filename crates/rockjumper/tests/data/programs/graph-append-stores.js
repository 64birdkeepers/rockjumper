// Appending element stores from compiled code, and what must not take them.
function fill(a, n, step) { for (let i = 0; i < n; i += step) a[i] = i * 2; return a; }
let s = 0;
for (let r = 0; r < 300; r++) {
  s += fill([], 1000, 1).length;
  s += fill(new Array(40000), 40000, 1)[39999];
  const gaps = fill([], 50, 2); s += gaps.length + (gaps[1] === undefined ? 1 : 0) + (1 in gaps ? 100 : 0);
  if (r === 150) { Object.defineProperty(Array.prototype, 7777, { set(v) { s += 1000000; }, configurable: true }); }
  if (r === 200) delete Array.prototype[7777];
  const frozen = Object.freeze([1, 2]); try { fill(frozen, 5, 1); } catch (e) { s += 3; }
  class Sub extends Array {} const sub = fill(new Sub(), 20, 1); s += sub.length;
  const mixed = fill([], 30, 1); mixed[30] = "x"; mixed[31] = 1.5; s += mixed.length;
}
print("append", s);
