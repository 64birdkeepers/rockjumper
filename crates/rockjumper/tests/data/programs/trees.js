// Binary trees, allocation and collection and nothing else.
function make(depth) {
  if (depth === 0) return { left: null, right: null };
  return { left: make(depth - 1), right: make(depth - 1) };
}
function check(node) {
  if (node.left === null) return 1;
  return 1 + check(node.left) + check(node.right);
}
var total = 0;
for (var depth = 4; depth <= 16; depth += 2) {
  var iterations = 1 << (16 - depth);
  for (var i = 0; i < iterations; i++) total += check(make(depth));
}
print("trees " + total);
