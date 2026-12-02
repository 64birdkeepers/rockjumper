// Repeated reads of memory merged where nothing between can write them, and kept apart where
// something can.
let t = 0;
const mix = (v) => { t = (t * 31 + ((typeof v === "number" ? Math.round(v * 64) : String(v).length * 7 + 3) | 0)) | 0; };

// A field read twice with a store between, through the same object under two names, and
// through two objects.
function aliasField(a, b) { const x = a.x; b.x = x + 1; return x * 100 + a.x; }
function otherSlot(a, b) { const x = a.x; b.y = x + 5; return x * 100 + a.x + a.y; }
for (let i = 0; i < 400; i++) {
  const o = { x: i, y: 1 }, p = { x: i + 7, y: 2 };
  mix(aliasField(o, o));
  mix(aliasField(o, p));
  mix(otherSlot(o, o));
  mix(otherSlot(o, p));
}

// An element read twice with a store between, the same cell, another cell, another array.
function aliasElement(a, b, i, j) { const x = a[i]; b[j] = x + 1; return x * 100 + a[i]; }
function rowTwice(m, i, j, k) { const x = m[i][j]; m[i][j] = x * 2; return x + m[i][j] + m[i][k]; }
for (let n = 0; n < 400; n++) {
  const a = [1, 2, 3, 4], b = [5, 6, 7, 8];
  mix(aliasElement(a, a, n & 3, n & 3));
  mix(aliasElement(a, a, n & 3, (n + 1) & 3));
  mix(aliasElement(a, b, n & 3, n & 3));
  const m = [[1, 2, 3], [4, 5, 6]];
  mix(rowTwice(m, n & 1, n % 3, (n + 1) % 3));
  mix(rowTwice(m, n & 1, 1, 1));
  mix(m[0][0] + m[1][2]);
}

// A length read twice with a push between, through an alias, a pop, an append past the end.
function pushed(a, b) { const n = a.length; b.push(n); return n * 10 + a.length; }
function popped(a, b) { const n = a.length; b.pop(); return n * 10 + a.length; }
function appended(a, b) { const n = a.length; b[b.length] = 1; return n * 10 + a.length + a[n]; }
for (let n = 0; n < 400; n++) {
  const a = [1, 2, 3], b = [4, 5];
  mix(pushed(a, a));
  mix(pushed(a, b));
  mix(popped(a, a));
  mix(popped(a, b));
  mix(appended(a, a));
  mix(appended(a, b));
}

// A call between two reads, one a callee written out in place that stores, one that cannot be,
// a setter, and a getter that changes what it reads.
const spy = { count: 0, get peek() { this.count++; return this.count; }, set poke(v) { this.count = v; } };
function viaFunction(o, f) { const x = o.x; f(o); return x * 100 + o.x; }
function viaElement(a, f) { const r = a[0]; f(a); return r * 100 + a[0]; }
function viaSetter(s) { const c = s.count; s.poke = c + 10; return c * 100 + s.count; }
function viaGetter(s) { const c = s.count; const g = s.peek; return c * 100 + g * 10 + s.count; }
const bump = (o) => { o.x += 1; };
const bumpElement = (a) => { a[0] += 1; };
function opaque(o) { if (o.x > 1e9) return opaque(o); o.x += 2; }
function opaqueElement(a) { if (a[0] > 1e9) return opaqueElement(a); a[0] += 2; }
for (let n = 0; n < 400; n++) {
  const o = { x: n };
  mix(viaFunction(o, bump));
  mix(viaFunction(o, opaque));
  mix(viaFunction(o, (q) => { q.x = -q.x; }));
  const a = [n, 2, 3];
  mix(viaElement(a, bumpElement));
  mix(viaElement(a, opaqueElement));
  mix(viaElement(a, (q) => { q[0] = q[0] * 3; }));
  mix(viaSetter(spy));
  mix(viaGetter(spy));
}

// A kind widened between two reads of one run, a double stored into a smi run, a string into
// either, and the run's holes.
function widen(a, v) { const x = a[0]; a[1] = v; return x + a[0] + a[1]; }
function widenLoop(a, v) { let s = 0; for (let k = 0; k < 3; k++) { s += a[0]; a[1] = v; s += a[0] + a[1]; } return s; }
function holey(a, i) { const x = a[i]; a[i] = 9; return x === undefined ? -1 : x + a[i]; }
for (let n = 0; n < 400; n++) {
  mix(widen([1, 2, 3], 4));
  mix(widen([1.5, 2, 3], 0.25));
  mix(widen([1, 2, 3], 0.5));
  mix(widen([1, 2, 3], "s"));
  mix(widen([1.5, 2, 3], "t"));
  mix(widenLoop([1, 2], 3));
  mix(widenLoop([1, 2], 0.5));
  mix(widenLoop([1, 2], "u"));
  mix(holey([1, , 3], 1));
  mix(holey([1, , 3], 2));
  mix(holey([1, 2, 3], n % 5));
}

// A prototype's slot written between two reads of it.
class Base { constructor(v) { this.v = v; } }
Base.prototype.k = 1;
function protoField(o) { const a = o.k; Base.prototype.k = a + 1; return a * 100 + o.k; }
function protoViaCall(o, f) { const a = o.k; f(); return a * 100 + o.k; }
for (let n = 0; n < 300; n++) {
  const o = new Base(n);
  mix(protoField(o));
  mix(protoViaCall(o, () => { Base.prototype.k += 3; }));
  mix(protoViaCall(o, () => {}));
}

// Suspension, another turn of the program runs between two reads.
const cell = { x: 0 };
function* gen(o) { const a = o.x; yield a; return a * 100 + o.x; }
async function waits(o) { const a = o.x; await null; return a * 100 + o.x; }
let async_sum = 0, pending = 200;
let finish = () => {};
for (let n = 0; n < 200; n++) {
  const it = gen(cell);
  const first = it.next().value;
  cell.x = n + 1;
  mix(first * 1000 + it.next().value);
  waits(cell).then((v) => { async_sum = (async_sum * 31 + v) | 0; if (--pending === 0) finish(); });
  cell.x = -n;
}

// A matrix of rows read and written through `get` and `set`, written out in place, the row is
// read twice per element, and rows may be one row.
class Matrix extends Array {
  get(r, c) { return this[r][c]; }
  set(r, c, v) { this[r][c] = v; }
  scale(k) { for (let i = 0; i < this.length; i++) for (let j = 0; j < this[i].length; j++) this.set(i, j, this.get(i, j) * k); }
  addRow(r1, r2) { for (let j = 0; j < this[r1].length; j++) this.set(r1, j, this.get(r1, j) + this.get(r2, j)); }
  swap(r1, r2) { for (let j = 0; j < this[r1].length; j++) { const x = this.get(r1, j); this.set(r1, j, this.get(r2, j)); this.set(r2, j, x); } }
  sum() { let s = 0; for (let i = 0; i < this.length; i++) for (let j = 0; j < this[i].length; j++) s += this.get(i, j); return s; }
}
function matrix(rows, cols, seed) {
  const m = new Matrix();
  for (let i = 0; i < rows; i++) { const row = []; for (let j = 0; j < cols; j++) row.push((i * cols + j + seed) % 7 - 3); m.push(row); }
  return m;
}
for (let n = 0; n < 200; n++) {
  const m = matrix(4, 5, n);
  m.scale(2);
  m.addRow(1, 1);
  m.addRow(0, 2);
  m.swap(1, 1);
  m.swap(0, 3);
  mix(m.sum());
  const d = matrix(3, 3, n);
  d.scale(0.5);
  mix(d.sum());
}

// A row read once per turn of a loop storing numbers into rows, merged only where no store can
// reach it.
function product(out, a, b, n) {
  for (let i = 0; i < out.length; i++) for (let j = 0; j < n; j++) out[i][j] = a[i][j] * b[i][j];
}
function accumulate(out, a, n) {
  for (let i = 0; i < out.length; i++) for (let j = 0; j < n; j++) out[i][j] = out[i][j] + a[i][j] * 2;
}
function replaceMid(a, spare, n) {
  let s = 0;
  for (let j = 0; j < n; j++) { a[0][j & 1] = j; if (j === 2) a[0] = spare; s += a[0][0] + a[0][1]; }
  return s;
}
function selfRow(a, n) {
  let s = 0;
  for (let j = 0; j < n; j++) { const row = a[0]; s += row.length; row[1] = j; s += row[1]; }
  return s;
}
function grid(rows, cols, seed, scale) {
  const g = [];
  for (let i = 0; i < rows; i++) { const row = []; for (let j = 0; j < cols; j++) row.push(((i * cols + j + seed) % 5 - 2) * scale); g.push(row); }
  return g;
}
const total = (g) => { let s = 0; for (const row of g) for (const v of row) s += v; return s; };
for (let n = 0; n < 300; n++) {
  const a = grid(3, 4, n, 1), b = grid(3, 4, n + 1, 1.5), out = grid(3, 4, 0, 1);
  product(out, a, b, 4);
  mix(total(out));
  product(a, a, b, 4);
  mix(total(a));
  accumulate(out, out, 4);
  mix(total(out));
  const shared = grid(3, 4, n, 1);
  shared[1] = shared[0];
  accumulate(shared, shared, 4);
  mix(total(shared));
  mix(replaceMid(grid(2, 2, n, 1), grid(2, 2, n + 3, 2), 8));
  const self = [0, 0, 0];
  self[0] = self;
  mix(selfRow(self, 6));
  const rows = [[1, 2], [3, 4]];
  mix(selfRow(rows, 6));
  mix(selfRow([[0.5, 1.5, 2.5]], 6));
}

// A long loop that is entered from the interpreter part-way through, over what the loop writes.
function osr(a, n) {
  let s = a[0];
  for (let i = 0; i < n; i++) { s += a[0]; a[0] = a[0] + 1; s += a[0]; }
  return s;
}
mix(osr([1, 2, 3], 5000));
mix(osr([1.5, 2, 3], 3000));

finish = () => { mix(async_sum); print(t); };
