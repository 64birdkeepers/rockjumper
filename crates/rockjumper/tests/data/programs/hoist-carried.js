// Loop-carried values `opt::hoist` lifts reads of only where they are one value on each way in.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 3000; r++) f(...rest); return f(...rest); }
const p = { x: 1, y: 0.5 }, q = { x: 2, y: 0.25 }, o = { x: 7, y: 1.75 };

// Never written, read once before the loop.
function kept(v, n) { let s = 0; for (let i = 0; i < n; i++) s += v.x; return s; }
// Set after its read to a value made before the loop, `p` on the first turn, `q` after.
function setAfter(a, b, n) { let v = a; let s = 0; for (let i = 0; i < n; i++) { s += v.x; v = b; } return s; }
function setAfterDouble(a, b, n) { let v = a; let s = 0; for (let i = 0; i < n; i++) { s += v * 1.5; v = b; } return s; }
// Two locals swapped every turn.
function swapped(a, b, n) {
  let v = a, w = b, s = 0;
  for (let i = 0; i < n; i++) { s = s * 3 + v.x; const t = v; v = w; w = t; }
  return s;
}
// Picked by the turn from two values made before the loop.
function picked(a, b, n) { let s = 0; for (let i = 0; i < n; i++) { const e = i & 1 ? a : b; s = s * 3 + e.x + e.y; } return s; }
function pickedNumber(a, b, n) { let s = 0; for (let i = 0; i < n; i++) { const e = i % 3 === 0 ? a : b; s += e * 2.5; } return s; }
// Set on one arm only, then read on every turn after.
function setOnce(a, b, n) { let v = a; let s = 0; for (let i = 0; i < n; i++) { s = s * 3 + v.x; if (i === 2) v = b; } return s; }
// Three values in turn, a ring of locals.
function ring(a, b, c, n) {
  let u = a, v = b, w = c, s = 0;
  for (let i = 0; i < n; i++) { s = (s * 5 + u.x) | 0; const t = u; u = v; v = w; w = t; }
  return s;
}
out.push(warm(kept, p, 20), warm(setAfter, p, q, 20), warm(setAfterDouble, 0.5, 0.25, 20), warm(swapped, p, q, 9));
out.push(warm(picked, p, q, 10), warm(pickedNumber, 0.5, 0.75, 20), warm(setOnce, p, q, 6), warm(ring, p, q, o, 10));
out.push(setAfter(o, p, 5), swapped(o, q, 4), picked(o, p, 5), setOnce(o, q, 6), ring(o, q, p, 7));

// Entered part-way through on a first, long call, the values of the entry and of the call differ.
function enteredSetAfter(a, b, n) { let v = a; let s = 0; for (let i = 0; i < n; i++) { s = (s * 3 + v.x) | 0; v = b; } return s; }
function enteredSwapped(a, b, n) {
  let v = a, w = b, s = 0;
  for (let i = 0; i < n; i++) { s = (s * 3 + v.x) | 0; const t = v; v = w; w = t; }
  return s;
}
out.push(enteredSetAfter(p, q, 300000), enteredSetAfter(o, p, 4), enteredSetAfter(q, o, 3));
out.push(enteredSwapped(p, q, 300001), enteredSwapped(o, p, 5), enteredSwapped(q, o, 2));

print(out.join(" "));
