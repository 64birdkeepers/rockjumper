// Arrays grown, walked and sorted with a comparator, the comparator a call back into JavaScript
// from a builtin.
var a = [];
for (var i = 0; i < 200000; i++) a.push((i * 2654435761) % 1000003);
var sum = 0;
for (var j = 0; j < a.length; j++) sum += a[j];
a.sort(function (x, y) { return x - y; });
var mapped = a.map(function (v) { return v & 1023; });
var filtered = mapped.filter(function (v) { return v > 512; });
var reduced = filtered.reduce(function (acc, v) { return acc + v; }, 0);
print("arrays " + sum + " " + a[0] + " " + a[a.length - 1] + " " + reduced);
