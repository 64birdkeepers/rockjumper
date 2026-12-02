// Inlined callees that hand back, throw, nest, change, coerce `this`, read captures and get too few
// arguments.
"use strict";
function point(x, y) { return { x, y }; }
function lenSq(p) { return p.x * p.x + p.y * p.y; }
function dist(a, b) { return lenSq(point(a.x - b.x, a.y - b.y)); }
function risky(v) { if (v === 777) throw new RangeError("seven"); return v + 1; }
function guarded(v) { try { return risky(v); } catch (e) { return -1; } }
function makeCounter() { let n = 0; return function step(by) { n += by; return n; }; }
const counter = makeCounter();
function useCounter(i) { return counter(i & 3); }
function pad(a, b, c) { return (c === undefined ? 10 : c) + a + (b | 0); }
function callPad(i) { return pad(i) + pad(i, 2); }
let pick = (v) => v * 2;
function viaVar(v) { return pick(v); }
let t = 0;
const a = { x: 1, y: 2 };
for (let i = 0; i < 40000; i++) {
  // A new layout and a string, the callee hands back.
  const b = i === 30000 ? { x: 1.5, y: "3" } : { x: i & 15, y: 7 };
  t += dist(a, b) + guarded(i % 1000) + useCounter(i) + callPad(i) + viaVar(i);
  if (i === 35000) pick = (v) => v + 1;
}
print(t, counter(0));
