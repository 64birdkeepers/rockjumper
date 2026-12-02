// Rows of integer zeros accumulating doubles, widened in place, so a body that borrowed the row as
// integers must be told.
class Mat extends Array { constructor(rows, cols) { super(); for (let i = 0; i < rows; i++) { const r = new Array(cols); r.fill(0); this.push(r); } this.rows = rows; this.columns = cols; }
  static zeros(r, c) { return new Mat(r, c); } }
function sumCol(matrix) { var sum = Mat.zeros(1, matrix.columns); for (var i = 0; i < matrix.rows; ++i) { for (var j = 0; j < matrix.columns; ++j) { sum[0][j] += matrix[i][j]; } } return sum; }
function sumRow(matrix) { var sum = Mat.zeros(matrix.rows, 1); for (var i = 0; i < matrix.rows; ++i) { for (var j = 0; j < matrix.columns; ++j) { sum[i][0] += matrix[i][j]; } } return sum; }
let seed = 7; function rnd() { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return seed / 0x80000000; }
let check = 0;
for (let round = 0; round < 400; round++) {
  const rows = 2 + (round % 5), cols = 2 + (round % 7);
  const m = new Mat(rows, cols);
  for (let i = 0; i < rows; i++) for (let j = 0; j < cols; j++) m[i][j] = (round % 3 === 0) ? ((i * j) | 0) : rnd() - 0.5;
  const s = sumCol(m), t = sumRow(m);
  for (let j = 0; j < cols; j++) check += s[0][j] * (j + 1);
  for (let i = 0; i < rows; i++) check += t[i][0] * (i + 2);

}
print("int-rows-widen " + check);
