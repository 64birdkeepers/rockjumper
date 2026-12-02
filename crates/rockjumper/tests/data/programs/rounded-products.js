// `(a * b) | 0` rounding the product to a double before truncating, past 2^53 not the machine's low
// word.
function products(a, b, n) {
  var s = 0;
  for (var i = 0; i < n; i++) {
    s = (s + ((a * b) | 0)) | 0;
    s = (s + ((a * 3) | 0)) | 0;
    s = (s ^ ((a + b + i) | 0)) | 0;
    a = (a + 1) | 0;
  }
  return s;
}
var checksum = 0;
for (var round = 0; round < 60; round++) checksum = (checksum + products(3 + round, 5, 500)) | 0;
for (var round = 0; round < 200; round++) checksum = (checksum + products(0x7ffffff0 - round, 0x7fffffff, 1000)) | 0;
print(checksum);
