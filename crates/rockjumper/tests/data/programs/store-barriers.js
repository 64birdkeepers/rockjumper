// The write barrier once per object between collection points, several young references stored in a
// row.
let t = 0;
const mix = (v) => { t = (t * 31 + (v | 0)) | 0; };

// An old object, written three young references in a row, over and over.
class Cell { a = null; b = null; c = null; n = 0; }
const old = [];
for (let i = 0; i < 64; i++) old.push(new Cell());
// Let them grow old, churn until a few collections have gone by.
let churn = 0;
for (let i = 0; i < 400000; i++) { const junk = { i, j: [i] }; churn += junk.j.length; }
mix(churn);
function refill(cell, i) {
  const x = { v: i }, y = [i, i + 1], z = "s" + i;
  cell.a = x;
  cell.b = y;
  cell.c = z;
  cell.n = i;
}
let checked = 0;
for (let r = 0; r < 4000; r++) {
  for (let k = 0; k < old.length; k++) refill(old[k], r * 64 + k);
  // Garbage between the rounds so the collections come while the cells hold the new references.
  for (let g = 0; g < 200; g++) { const junk = { g, h: [g, g] }; checked += junk.h.length; }
  for (let k = 0; k < old.length; k += 9) { const c = old[k]; checked += c.a.v + c.b[1] + c.c.length + c.n; }
}
mix(checked);

// The same with a call between the stores, which can collect, each store its own.
function between(cell, i, make) {
  cell.a = { v: i };
  const y = make(i);
  cell.b = y;
  cell.c = "t" + i;
}
let called = 0;
for (let r = 0; r < 3000; r++) {
  for (let k = 0; k < old.length; k++) between(old[k], r + k, (i) => [i, i * 2, { w: i }]);
  for (let g = 0; g < 150; g++) { const junk = [g, { g }]; called += junk.length; }
  for (let k = 0; k < old.length; k += 7) { const c = old[k]; called += c.a.v + c.b[1] + c.b[2].w + c.c.length; }
}
mix(called);

// Array elements stored in a row, and an array's length grown by pushes.
const arrays = [];
for (let i = 0; i < 32; i++) arrays.push(new Array(8).fill(0));
for (let i = 0; i < 200000; i++) { const junk = [i, i]; t = (t + junk.length) | 0; }
function elements(a, i) { const p = { i }, q = { i: i + 1 }; a[0] = p; a[1] = q; a[2] = [i]; a.push({ last: i }); a.length = 8; }
let held = 0;
for (let r = 0; r < 5000; r++) {
  for (let k = 0; k < arrays.length; k++) elements(arrays[k], r + k);
  for (let g = 0; g < 100; g++) { const junk = { g }; held += junk.g & 1; }
  for (let k = 0; k < arrays.length; k += 5) { const a = arrays[k]; held += a[0].i + a[1].i + a[2][0]; }
}
mix(held);

// Classes whose constructors are not written out in place, many shapes at one site, a
// constructor too big, and fields of every kind.
class A0 { p = 1; q = "a"; r = null; constructor(x) { this.p += x; this.s = [x]; this.t = { x }; } }
class A1 { p = 2; q = "b"; r = undefined; constructor(x) { this.p += x; this.s = [x, x]; this.t = { x, y: x }; this.u = 1; } }
class A2 { p = 3; q = "c"; r = true; constructor(x) { this.p += x; this.s = []; this.t = null; this.u = 2; this.v = 3; } }
class A3 { p = 4; q = "d"; r = 0.5; constructor(x) { this.p += x; this.s = [x]; this.t = {}; } }
class A4 { p = 5; q = "e"; r = 7n; constructor(x) { this.p += x; this.s = 1; this.t = 2; } }
class Big {
  a0 = 0; a1 = 1; a2 = 2; a3 = 3; a4 = 4; a5 = 5; a6 = 6; a7 = 7; a8 = 8; a9 = 9; b0 = null; b1 = "x"; b2 = {}; b3 = [];
  constructor(v) { this.a0 = v; this.b2 = { v }; this.b3 = [v, v]; this.c0 = v; this.c1 = "c" + v; }
}
const kinds = [A0, A1, A2, A3, A4];
const keep = [];
let built = 0;
for (let i = 0; i < 60000; i++) {
  const C = kinds[(i * 7 + (i >> 3)) % 5];
  const o = new C(i & 255);
  const big = new Big(i);
  built += o.p + o.q.length + (o.s === 1 ? 1 : o.s.length) + (o.t ? 1 : 0) + big.a0 + big.a9 + big.b2.v + big.b3[1] + big.c1.length;
  if ((i & 127) === 0) keep.push(o, big);
}
for (const o of keep) built += o.p + (o instanceof Big ? o.c0 : o.q.length);
mix(built);

print(t);
