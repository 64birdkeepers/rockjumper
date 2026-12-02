// Building objects by constructor and literal and reading them back, every `this.x = x` the same
// transition.
function Point(x, y, z) {
  this.x = x;
  this.y = y;
  this.z = z;
}

Point.prototype.total = function () {
  return this.x + this.y + this.z;
};

var sum = 0;
for (var i = 0; i < 2000000; i++) {
  var p = new Point(i, i + 1, i + 2);
  sum += p.total();
}

// The same shape built as a literal, which takes a different path through the compiler.
var count = 0;
for (var i = 0; i < 1000000; i++) {
  var q = { x: i, y: i + 1, z: i + 2 };
  count += q.x + q.z;
}

print("objects " + sum + " " + count);
