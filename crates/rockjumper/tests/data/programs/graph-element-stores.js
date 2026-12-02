// Holes of `new Array(n)` filled in place until an element on `Array.prototype` makes them its
// business.
function row(n, k) { var a = new Array(n); for (var i = 0; i < n; i++) a[i] = i * k + 0.25; return a; }
function total(a) { var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s; }
var t = 0;
for (var r = 0; r < 3000; r++) t += total(row(50, r % 5));
Array.prototype[3] = 1000;   // an element on the prototype, holes read and fill differently now
var b = new Array(6); b[0] = 1; t += b[3] + total(row(10, 2));
print(t);
