// A loop dispatching on its receiver's layout, entered part way by a long first call and at the top
// by every later one.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 300; r++) f(...rest); return f(...rest); }

class Rows extends Array {
  constructor(rows, columns) { super(rows); this.rows = rows; this.columns = columns; for (let i = 0; i < rows; i++) this[i] = new Array(columns).fill(0); }
  get(r, c) { return this[r][c]; }
  set(r, c, v) { this[r][c] = v; }
}
class Transposed {
  constructor(m) { this.matrix = m; this.rows = m.columns; this.columns = m.rows; }
  get(r, c) { return this.matrix.get(c, r); }
  set(r, c, v) { this.matrix.set(c, r, v); }
}
class Scaled {
  constructor(m, k) { this.matrix = m; this.k = k; this.rows = m.rows; this.columns = m.columns; }
  get(r, c) { return this.matrix.get(r, c) * this.k; }
  set(r, c, v) { this.matrix.set(r, c, v / this.k); }
}

function product(a, b) {
  const m = a.rows, n = a.columns, p = b.columns;
  const result = new Rows(m, p);
  const column = new Array(n);
  for (let j = 0; j < p; j++) {
    for (let k = 0; k < n; k++) column[k] = b.get(k, j);
    for (let i = 0; i < m; i++) {
      let s = 0;
      for (let k = 0; k < n; k++) s += a.get(i, k) * column[k];
      result.set(i, j, s);
    }
  }
  return result;
}
function filled(rows, columns, seed) {
  const m = new Rows(rows, columns);
  for (let i = 0; i < rows; i++) for (let j = 0; j < columns; j++) m.set(i, j, ((i * 7 + j * 3 + seed) % 11) * 0.5 - 2);
  return m;
}
function digest(m) { let s = 0; for (let i = 0; i < m.rows; i++) for (let j = 0; j < m.columns; j++) s = (s * 31 + Math.round(m.get(i, j) * 1000)) | 0; return s; }

// The first call is the long one, the body is made while its innermost loop is running.
const big = filled(48, 48, 1), bigger = filled(48, 48, 2);
out.push(digest(product(big, bigger)));
// And then calls alternate the receiver's layout.
const x = filled(6, 5, 3), y = filled(5, 4, 4), z = filled(6, 4, 5);
out.push(digest(warm(product, x, y)));
out.push(digest(product(new Transposed(y), new Transposed(x))));
out.push(digest(product(x, new Transposed(new Transposed(y)))));
out.push(digest(product(new Scaled(x, 2), y)), digest(product(new Transposed(z), x)));
for (let r = 0; r < 40; r++) {
  const a = r & 1 ? new Transposed(z) : x;
  const b = r & 2 ? new Transposed(filled(4, 6, r)) : filled(6, 3, r);
  if (a.columns === b.rows) out.push(digest(product(a, b)));
}
// A receiver whose layout changes under the loop, a field added to the matrix between two calls.
x.extra = 1;
out.push(digest(product(x, y)));
const odd = new Transposed(y); odd.note = "n";
out.push(digest(product(odd, new Transposed(x))));

// The same shape without a class, an object literal of each of two layouts, a call per element.
function dot(u, v, n) { let s = 0; for (let k = 0; k < n; k++) s += u.at(k) * v.at(k); return s; }
const ua = { data: [1, 2, 3, 4], at(k) { return this.data[k]; } };
const ub = { scale: 3, at(k) { return k * this.scale; }, tag: "b" };
out.push(dot(ua, ub, 4), dot(ub, ua, 4), dot(ua, ua, 4), warm(dot, ub, ub, 4));
out.push(dot(ua, ub, 3000000), dot(ub, ua, 3), dot(ua, ua, 2));

print(out.join(" "));
