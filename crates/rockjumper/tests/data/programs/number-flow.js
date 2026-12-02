// Repeated numeric use of immutable record fields and an ordinary parameter.
// The point and scale vary, and every term contributes to the accumulated result.
function evaluate(point, scale) {
    var x = point.x * scale, y = point.y * scale;
    return x * point.x + y * point.y + scale * point.x + scale * point.y;
}
var points = [];
for (var i = 0; i < 16; i++) points.push({x: i * 0.25 + 1, y: i * 0.5 + 2});
var total = 0;
for (var j = 0; j < 2000000; j++) total += evaluate(points[j & 15], (j & 7) + 0.5);
print('number-flow ' + total.toFixed(3));
