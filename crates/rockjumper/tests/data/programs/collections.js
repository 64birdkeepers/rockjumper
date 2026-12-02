// `Map` and `Set`, hashing, insertion order, and deleting while iterating.
var m = new Map();
for (var i = 0; i < 200000; i++) m.set("k" + i, i);
var hits = 0;
for (var j = 0; j < 200000; j += 3) if (m.get("k" + j) === j) hits++;
for (var d = 0; d < 200000; d += 2) m.delete("k" + d);
var walked = 0;
m.forEach(function (v) { walked += v; });
var s = new Set();
for (var k = 0; k < 200000; k++) s.add(k % 50021);
print("collections " + m.size + " " + hits + " " + walked + " " + s.size);
