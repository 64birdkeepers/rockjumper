// An object's fields written through a parameter, two reads and two writes a turn on the same
// object.
function Point(x, y) {
  this.x = x;
  this.y = y;
}

function step(p, k) {
  p.x = (p.y + 1) % 1000003;
  p.y = (p.x * k) % 1000003;
  return p.x + p.y;
}

function run(p, n) {
  var total = 0;
  for (var i = 0; i < n; i++) {
    p.x = (p.y + 1) % 1000003;
    p.y = (p.x * 2) % 1000003;
    total = (total + p.x) % 1000003;
  }
  return total;
}

var p = new Point(1, 2);
var total = 0;
for (var k = 0; k < 400; k++) {
  p.x = 1;
  p.y = 2;
  total = (total + run(p, 5000) + step(p, 2)) % 1000003;
}
print("fields " + total);
