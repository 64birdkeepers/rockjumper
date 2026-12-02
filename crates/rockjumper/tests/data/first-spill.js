// Objects grown past their record in compiled code, literals of four given a fifth and more,
// constructors' objects given fields later, values read back, and a collection in between.
"use strict";
function lit(i) { const o = { a: i, b: 2, c: 3, d: 4 }; o.e = i * 2; if (i & 1) { o.f = "x" + i; o.g = [i]; } return o; }
function Node(x) { this.x = x; this.y = 0; this.z = 0; }
function clean(n, i) { n.f = i; n.g = i + 1; n.h = null; n.open = false; n.closed = true; n.parent = n; return n; }
let sum = 0, keep = [];
for (let i = 0; i < 20000; i++) {
  const o = lit(i);
  sum = (sum + o.e + (o.f ? o.f.length + o.g[0] : 0)) | 0;
  const n = clean(new Node(i), i);
  sum = (sum + n.f + n.g + (n.parent === n ? 1 : 0)) | 0;
  if (i % 100 === 0) keep.push(o, n);
}
let check = 0;
for (const k of keep) check = (check + (k.e | 0) + (k.g | 0) + Object.keys(k).length) | 0;
globalThis.spillReport = ("spill " + sum + " " + check + " " + JSON.stringify(keep[2]) + " " + Object.keys(keep[5]).join());
