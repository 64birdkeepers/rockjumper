// Products, negations and inlined callees meeting `-0` after a warm-up of integers.
function times(a, b) { return a * b; }
function negate(a) { return -a; }
function scaled(value) { return value * 3; }
function twice(value) { return scaled(value) + scaled(value); }
var checksum = 0;
for (var i = 1; i < 3000; i++) {
  checksum += times(i, 3) + negate(i) + twice(i & 7);
}
var signs = [times(0, -2), times(-5, 0), negate(0), twice(-0), times(-0, 1), negate(-2147483648)];
for (var k = 0; k < signs.length; k++) checksum = checksum * 3 + (Object.is(signs[k], -0) ? 1 : 2) + (signs[k] > 0 ? 4 : 0);
print(checksum);
