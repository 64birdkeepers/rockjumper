// Escaping constructor instances keep the allocations and three field stores observable.
function Point(x, y, z) { this.x = x; this.y = y; this.z = z; }
var points = new Array(1024), total = 0;
for (var batch = 0; batch < 500; batch++) {
  for (var i = 0; i < points.length; i++) {
    var point = new Point(i + batch, i - batch, i ^ batch);
    points[i] = point;
    total += point.x + point.y + point.z;
  }
}
print('field-init ' + total + ':' + points[511].z);
