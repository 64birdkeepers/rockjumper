// A `? :` over an `&&` returning a boxed value, and a loop whose test follows its body.
function isNewLine(code) { return code === 10 || code === 13 || code === 0x2028 || code === 0x2029; }
function nextLineBreak(code, from, end) {
  if (end === void 0) end = code.length;
  for (var i = from; i < end; i++) {
    var next = code.charCodeAt(i);
    if (isNewLine(next)) return i < end - 1 && next === 13 && code.charCodeAt(i + 1) === 10 ? i + 2 : i + 1;
  }
  return -1;
}
function chain(i, end, next) { return i < end - 1 && next === 13 ? i + 2 : i + 1; }
function half(x) { return x > 3 ? x / 2 : x * 2; }
function test(x) { return x > 3 && x < 9; }
function w(n) { var s = 0; var i = 0; while (i < n) { s += i; i++; } return s; }
function d(n) { var s = 0; var i = 0; do { s += i; i++; } while (i < n); return s; }
function f(n) { var s = 0; for (var i = 0; i < n; i++) { if (i % 3 == 0) continue; s += i; } return s; }
function nest(n) { var s = 0; for (var i = 0; i < n; i++) for (var j = 0; j < i; j++) s += j; return s; }
function brk(n) { var s = 0; var i = 0; while (true) { if (i >= n) break; s += i; i++; } return s; }
function lst(o) { var c = 0; while (o != null) { c++; o = o.next; } return c; }
function ors(a, b) { var n = 0; for (var i = 0; i < 50; i++) { if (a || i > b && i < 40) n++; } return n; }
var text = "abc\ndef\r\nghi jkl mno\npqr";
var list = null;
for (var k = 0; k < 20; k++) list = { next: list };
var sum = 0;
for (var r = 0; r < 4000; r++) {
  sum += nextLineBreak(text, r % 20, text.length) + chain(r % 7, 5, (r % 3) ? 13 : 10);
  sum += half(r % 11) + (test(r % 12) ? 1 : 0);
  sum += w(r % 50) + d(r % 50 + 1) + f(r % 50) + nest(r % 20) + brk(r % 50) + lst(list) + ors(r & 1, r % 40);
}
for (var r = 0; r < 4000; r++) sum += nextLineBreak(text, (r % 20) + 0.5, text.length);
for (var r = 0; r < 4000; r++) sum += nextLineBreak(text, r % 20);
print(sum);
