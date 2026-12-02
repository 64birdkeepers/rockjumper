// Bitwise operators on booleans and on what `~` flips, `(a >= b) & 1`, a boolean in a local, `~x`
// of integers, doubles, and a boolean, and an operand that is sometimes `undefined`.
function f(a, b, c) {
  var ge = a >= b;
  var t = (ge & 1) + ((a < b) | 0) + (~a) + (~(a * 0.5)) + (~ge) + ((c === 3) ^ 1) + (true << 3);
  return t;
}
function g(x) { return (x | 0) + ~x; }
var t = 0;
for (var i = 0; i < 30000; i++) {
  t += f(i & 15, 7, i & 3) + g(i > 20000 ? undefined : i) + g(i & 1 ? true : 2.5);
}
print(t);
