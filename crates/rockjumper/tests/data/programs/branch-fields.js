// Advance moving points inside a box. Boundary reflections update velocities,
// every path then writes positions and consumes the resulting state.
function advance(point, limit) {
    var x = point.x + point.vx, y = point.y + point.vy;
    if (x < 0) {
        x = -x;
        point.vx = -point.vx;
    } else if (x > limit) {
        x = 2 * limit - x;
        point.vx = -point.vx;
    }
    if (y < 0) {
        y = -y;
        point.vy = -point.vy;
    } else if (y > limit) {
        y = 2 * limit - y;
        point.vy = -point.vy;
    }
    point.x = x;
    point.y = y;
    return point.x + point.y + point.vx + point.vy;
}
var points = [];
for (var i = 0; i < 16; i++) {
    points.push({x: i * 0.5, y: i * 0.75, vx: (i & 3) + 0.25, vy: (i & 7) + 0.5});
}
var total = 0;
for (var step = 0; step < 2000000; step++) total += advance(points[step & 15], 64);
var state = 0;
for (var i = 0; i < points.length; i++) state += points[i].x + points[i].y;
print('branch-fields ' + total.toFixed(3) + ':' + state.toFixed(3));
