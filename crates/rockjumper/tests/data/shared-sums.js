// A sum two thirty-two-bit sums both read, as SHA-256's `d`, with whole doubles past 2^31 and
// fractions where integers were bet.
function round(words, k, n) {
  var h = 0x6a09e667 | 0, m = 0;
  for (var c = 0; c < 64; c++) {
    var d = words[c & 15];
    d = d + n + (m >>> 6 ^ m << 26) + k[c & 7];
    m = (n + d) | 0;
    h = (d + (h ^ m) + (h >>> 2 ^ h << 30)) | 0;
    n = (n ^ h) | 0;
  }
  return h ^ m;
}
var words = [];
for (var i = 0; i < 16; i++) words.push((i * 0x9e3779b9) | 0);
var k = [0x428a2f98, 0x71374491, -0x4a3f0431, -0x164a245b, 0x3956c25b, 0x59f111f1, -0x6dc07d5c, -0x54e3a12b];
var sum = 0;
for (var r = 0; r < 300; r++) sum = (sum + round(words, k, r)) | 0;
var tail = words.slice();
tail[15] = 0x80000000 + 31 * 0x10000000000;
var partial = round(tail, k, 7);
var frac = words.slice();
frac[3] = 0.5;
var fraction = round(frac, k, 9);
function both(a, b, c) {
  var s = a + b + c;
  return ((s + 1) | 0) + ((s - 1) | 0) + (s > 3e9 ? 1 : 0);
}
var t = 0;
for (var j = 0; j < 300; j++) t = (t + both(j * 0x01000193, 0x7fffffff, j)) | 0;
// The words from a `Uint32Array` on one call and an array on the next, the word added is a phi of
// an unsigned word and an array's element, as pbkdf2's HMAC reads them.
var typed = new Uint32Array(16);
for (var i = 0; i < 16; i++) typed[i] = (i * 0x85ebca6b) >>> 0;
var mixed = 0;
for (var r = 0; r < 300; r++) mixed = (mixed + round(r & 1 ? typed : words, k, r)) | 0;
var sharedSumsResult = [sum, partial, fraction, t, mixed].join(",");
