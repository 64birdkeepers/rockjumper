// An element store of a value a loop carries as an integer phi in an optimised body, which the
// store must box.
function am(xs, w, j, c, n) {
  var i = 0;
  while (--n >= 0) {
    var l = (xs[i++] & 0x3fff) * 3 + w[j] + c;
    c = l >> 12;
    w[j++] = l & 0xfff;
  }
  return c;
}
function multiply(a, b, r) {
  var i = a.length;
  while (--i >= 0) r[i] = 0;
  for (i = 0; i < b.length; ++i) r[i + a.length] = am(a, r, i, b[i] & 7, a.length);
  return r;
}
var checksum = 0, a = [], b = [];
for (var d = 0; d < 19; d++) { a.push((d * 977) & 0x3fff); b.push((d * 131) & 0x3fff); }
for (var round = 0; round < 4000; round++) {
  var r = new Array(38).fill(0);
  a[round % 19] = (round * 7919) & 0x3fff;
  multiply(a, b, r);
  for (var k = 0; k < 38; k++) checksum = (checksum * 31 + (Number.isInteger(r[k]) ? r[k] : 100000)) % 1000000007;
}
print(checksum);
