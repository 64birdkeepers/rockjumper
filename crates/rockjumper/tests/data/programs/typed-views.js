// A typed array checked once in a body, base and length read once, until something that can move or
// detach the buffer runs.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 3000; r++) f(...rest); return f(...rest); }

// Sixteen accesses of three views in one body, as a matrix product does.
function product(a, b, c) {
  const a0 = a[0], a1 = a[1], a2 = a[2], a3 = a[3], b0 = b[0], b1 = b[1], b2 = b[2], b3 = b[3];
  c[0] = a0 * b0 + a1 * b1; c[1] = a2 * b2 + a3 * b3; c[2] = a0 * b2 + a1 * b3; c[3] = a2 * b0 + a3 * b1;
  c[4] = c[0] + c[1]; c[5] = c[2] - c[3]; c[6] = c[4] * 0.5; c[7] = c[5] / 3;
  return c[0] + c[1] + c[2] + c[3] + c[4] + c[5] + c[6] + c[7];
}
const f64 = (...v) => new Float64Array(v);
out.push(warm(product, f64(1, 2, 3, 4), f64(5, 6, 7, 8), new Float64Array(8)));
out.push(product(f64(0.5, 1.5, 2.5, 3.5, 9), f64(1, 0, 0, 1, 9), new Float64Array(8)));
// The same body over other kinds, and over arrays.
out.push(product(new Float32Array([1, 2, 3, 4]), new Float32Array([5, 6, 7, 8]), new Float64Array(8)));
out.push(product(new Int32Array([1, 2, 3, 4]), new Int32Array([5, 6, 7, 8]), new Float32Array(8)));
out.push(product([1, 2, 3, 4], [5, 6, 7, 8], new Float64Array(8)));
out.push(product(f64(1, 2, 3, 4), f64(5, 6, 7, 8), new Uint8Array(8)));
// Too short a view, the sixth access reads past the end.
out.push(product(f64(1, 2, 3, 4), f64(5, 6, 7, 8), new Float64Array(5)));

// Two views of one buffer, a write through one is what the other reads next.
function aliased(n) {
  const buf = new ArrayBuffer(32);
  const f = new Float64Array(buf), i = new Int32Array(buf), b = new Uint8Array(buf);
  let s = 0;
  for (let k = 0; k < n; k++) { f[k & 3] = k + 0.5; s += i[(k & 3) * 2] + i[(k & 3) * 2 + 1] + b[k & 31]; i[0] = k; s += f[0]; }
  return s;
}
out.push(warm(aliased, 50), aliased(7));

// A buffer that grows between two accesses, a length-tracking view reads what the first did not
// reach.
function grows(n) {
  const buf = new ArrayBuffer(8, { maxByteLength: 64 });
  const v = new Uint8Array(buf);
  let s = 0;
  for (let k = 0; k < n; k++) {
    s += v.length; v[0] = k; s += v[7] | 0;
    buf.resize(8 + (k % 5) * 8);
    s += v.length + (v[15] | 0) + (v[39] | 0); v[39] = 1; s += v[39] | 0;
  }
  return s;
}
out.push(warm(grows, 30), grows(11));

// A buffer that is detached between two accesses, the second one reads nothing.
function detaches(n) {
  let s = 0;
  for (let k = 0; k < n; k++) {
    const buf = new ArrayBuffer(16);
    const v = new Float64Array(buf);
    v[0] = k; s += v[0] + v[1];
    if (k % 3 === 2) buf.transfer();
    s += (v[0] === undefined ? -1 : v[0]) + (v.length === 0 ? 100 : 0) + (v[1] === undefined ? -2 : v[1]);
  }
  return s;
}
out.push(warm(detaches, 30), detaches(8));

// A variable that is one of two views at a join, and the accesses after it.
function joins(x, y, flag) {
  const t = flag ? x : y;
  t[0] = 1.5; t[1] = t[0] + 1;
  x[2] = t[1] * 2;
  return t[0] + t[1] + x[2] + y[2];
}
const px = f64(0, 0, 0, 0), py = f64(0, 0, 0, 0);
out.push(warm(joins, px, py, true), joins(px, py, false), joins(px, px, true), joins(new Int32Array(4), f64(0, 0, 0, 0), true));

// A loop with both a read and a write of the same view, and a second view whose length is the
// bound.
function scan(src, dst) { let s = 0; for (let k = 0; k < dst.length; k++) { dst[k] = src[k] * 2 + src[k + 1]; s += dst[k]; } return s; }
out.push(warm(scan, f64(1, 2, 3, 4, 5, 6), new Float64Array(5)), scan(f64(1, 2, 3), new Float64Array(5)), scan(new Int32Array([1, 2, 3, 4, 5, 6]), new Float32Array(5)));

// Entered part-way through on a first, long call.
function long(a, b, n) { let s = 0; for (let k = 0; k < n; k++) { a[k & 15] = b[k & 15] + k; s += a[(k + 1) & 15]; } return s; }
out.push(long(new Float64Array(16), new Float64Array(16), 300000), long(new Float64Array(16), new Int32Array(16), 5));

print(out.join(" "));
