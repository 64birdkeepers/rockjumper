// A rest parameter in a compiled body, its array made by the engine from where the caller left the
// arguments.
function visit(index, func, ...rest) { return index + func * 3 + rest.length * 7 + (rest[1] | 0); }
function spread(a, ...more) { var s = a; for (var i = 0; i < more.length; i++) s = (s * 31 + more[i]) | 0; return s; }
var checksum = 0;
for (var i = 0; i < 20000; i++) {
  checksum = (checksum + visit(i, 2) + visit(i, 2, 5) + visit(i, 2, 5, i & 7, 9)) % 1000000007;
  checksum = (checksum + spread(i) + spread(i, 1, 2, 3) + spread(i, i, i + 1)) % 1000000007;
}
print(checksum);
