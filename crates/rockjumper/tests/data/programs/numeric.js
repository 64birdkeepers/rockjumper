// Numeric bodies of arithmetic on locals, called often enough to compile.
function sum(n) {
  var s = 0;
  for (var i = 0; i < n; i++) s = s + i;
  return s;
}

function mandel(cx, cy, limit) {
  var x = 0, y = 0, n = 0;
  while (n < limit) {
    var xx = x * x, yy = y * y;
    if (xx + yy > 4) break;
    y = 2 * x * y + cy;
    x = xx - yy + cx;
    n = n + 1;
  }
  return n;
}

var total = 0;
for (var k = 0; k < 300; k++) total = total + sum(20000);

var inside = 0;
for (var py = 0; py < 200; py++) {
  for (var px = 0; px < 200; px++) {
    inside = inside + mandel(px / 100 - 1.5, py / 100 - 1, 200);
  }
}

print("numeric " + total + " " + inside);
