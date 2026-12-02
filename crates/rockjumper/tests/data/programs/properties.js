// Property access on objects sharing a shape and on objects whose shape splits.
function Point(x, y) { this.x = x; this.y = y; }
var same = [];
for (var i = 0; i < 20000; i++) same.push(new Point(i, i + 1));
var sum = 0;
for (var pass = 0; pass < 60; pass++) {
  for (var j = 0; j < same.length; j++) sum += same[j].x + same[j].y;
}
var mixed = [];
for (var k = 0; k < 20000; k++) {
  var p = new Point(k, k + 1);
  if (k % 3 === 0) p.z = k;
  mixed.push(p);
}
var other = 0;
for (var pass2 = 0; pass2 < 60; pass2++) {
  for (var m = 0; m < mixed.length; m++) other += mixed[m].x;
}
print("properties " + sum + " " + other);
