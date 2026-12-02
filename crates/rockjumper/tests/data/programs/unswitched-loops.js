// Loops copied per answer of a test they do not change (`opt::unswitch`), then a third receiver,
// holes and objects arriving.
(function () {
  class Grid {
    constructor(rows, cols, f) {
      this.rows = rows;
      this.cols = cols;
      this.data = [];
      for (let i = 0; i < rows; i++) {
        const row = new Array(cols);
        for (let j = 0; j < cols; j++) row[j] = f(i, j);
        this.data.push(row);
      }
    }
    at(i, j) { return this.data[i][j]; }
  }
  class Flip {
    constructor(grid) { this.grid = grid; this.rows = grid.cols; this.cols = grid.rows; }
    at(i, j) { return this.grid.at(j, i); }
  }
  class Line {
    constructor(n) { this.v = []; for (let i = 0; i < n; i++) this.v.push(i * 3 - 7); this.rows = 3; this.cols = n; }
    at(i, j) { return this.v[j] + i; }
  }
  function dot(m, i, w) {
    let s = 0, k = 0;
    for (k = 0; k < w.length; k++) s += m.at(i, k) * w[k];
    return s + k;
  }
  function firstOver(m, i, w, limit) {
    for (let k = 0; k < w.length; k++) {
      const v = m.at(i, k) * w[k];
      if (v > limit) return k;
    }
    return -1;
  }
  function guarded(m, i, w) {
    let s = 0;
    if (w.length > 2) {
      for (let k = 0; k < w.length; k++) s += m.at(i, k);
    }
    return s;
  }
  const clean = (value) => (value === value ? value : 1000);
  function run(ms, w, n) {
    let total = 0;
    for (let it = 0; it < n; it++) {
      const m = ms[it % ms.length];
      for (let i = 0; i < m.rows; i++) {
        total += clean(dot(m, i, w)) + clean(firstOver(m, i, w, 20)) + clean(guarded(m, i, w));
      }
    }
    return total;
  }
  function long(m, w) {
    let t = 0;
    for (let r = 0; r < 300000; r++) {
      for (let k = 0; k < w.length; k++) t += m.at(r & 3, k) * w[k];
    }
    return t;
  }
  const square = new Grid(6, 6, (i, j) => ((i * 7 + j * 3) % 11) / 4);
  const flip = new Flip(square);
  const w = [0.5, 1.25, -2, 3, 0.75, 1.5];
  const out = [];
  out.push(run([square, flip], w, 40000).toFixed(4));
  out.push(run([square, flip, new Line(6)], w, 20000).toFixed(4));
  square.data[2][3] = undefined;
  delete square.data[4][1];
  out.push(run([flip, square], w, 3000).toFixed(4));
  square.data[2][3] = 1.5;
  square.data[4][1] = 2;
  square.data[1][2] = { valueOf() { return 4; } };
  out.push(run([square, flip], w, 3000).toFixed(4));
  out.push(long(flip, w).toFixed(4));
  print(out.join(" "));
})();
