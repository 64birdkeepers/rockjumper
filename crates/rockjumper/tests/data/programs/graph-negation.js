// `-x`, of a constant (`a + -6` an integer sum), of integers that stay ones, and of the two that do
// not, zero, whose negation is `-0`, and the smallest integer, which overflows.
function index(a, i) { return a[i + -2] + a[-(-i)]; }
function neg(x) { return -x; }
var a = [1, 2, 3, 4, 5, 6, 7, 8], t = 0;
for (var i = 0; i < 30000; i++) {
  t += index(a, 2 + (i & 3)) + neg(i + 1);
  if (i === 20000) t += (1 / neg(0) < 0 ? 7 : 0) + neg(-2147483648) + neg(2147483647);
  if (i > 25000) t += neg(i * 0.5);
}
print(t, 1 / neg(0), neg(-2147483648));
