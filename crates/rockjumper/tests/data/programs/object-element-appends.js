// Digits kept as indexed elements of an ordinary object, grown one past the end and updated in
// place.
function Digits() { this.t = 0; }
function grow(x, n) { while (x.t < n) x[x.t++] = 0; return x; }
function mix(x, n, seed) {
  var c = seed;
  for (var i = 0; i < n; i++) {
    x[i + 1] += (c & 0x3fff);
    x[i] = (x[i] * 3 + (x[i + 1] >> 2)) & 0xfffffff;
    c = (c * 1103515245 + 12345) & 0x7fffffff;
  }
  return x[n - 1] + x[0];
}
var checksum = 0;
for (var round = 0; round < 3000; round++) {
  var x = grow(new Digits(), 40 + (round & 7));
  checksum = (checksum + mix(x, 36, round)) | 0;
  if (round % 97 === 0) x[-1] = 5, checksum = (checksum + x[-1] + x.t) | 0;
}
print(checksum);
