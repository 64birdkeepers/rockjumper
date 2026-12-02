// `for…in`, map and set iterators stepped in the chain while names and entries are added, deleted
// and cleared.
var out = [];
var o = { a: 1, b: 2, c: 3 };
var proto = { inherited: 1 };
var child = Object.create(proto); child.own = 2;
var total = 0, seen = '';
for (var r = 0; r < 3000; r++) {
  for (var k in o) total += o[k];
  for (var k2 in child) if (r === 0) seen += k2;
  if (r === 1500) { o.d = 4; }
}
var deleting = { x: 1, y: 2, z: 3 }, visited = '';
for (var k in deleting) { visited += k; delete deleting.y; }
var adding = { p: 1 }, added = '';
for (var k in adding) { added += k; adding.q = 2; }
var nested = '';
var outer = { m: 1, n: 2 }, inner = { i: 1, j: 2 };
for (var a in outer) for (var b in inner) nested += a + b;
var arr = [10, 20, 30], arrKeys = '';
for (var i in arr) arrKeys += i + typeof i;
out.push(total, seen, visited, added, nested, arrKeys);


var m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]), st = new Set([1, 2, 3]);
var t = 0, s = '';
for (var r = 0; r < 2000; r++) {
  for (var [k, v] of m) t += k;
  for (var x of st) t += x;
  for (var key of m.keys()) t += key;
  for (var val of m.values()) if (r === 0) s += val;
  for (var e of st.entries()) if (r === 0) s += e[0] + e[1];
}
var grow = new Set([1]), grown = '';
for (var x of grow) { grown += x; if (x < 5) grow.add(x + 1); }
var shrink = new Map([[1, 1], [2, 2], [3, 3]]), shrunk = '';
for (var [k] of shrink) { shrunk += k; shrink.delete(2); }
var cleared = new Set([1, 2, 3]), afterClear = '';
for (var x of cleared) { afterClear += x; if (x === 1) { cleared.clear(); cleared.add(9); } }
out.push(t, s, grown, shrunk, afterClear);
var it = m[Symbol.iterator](); var proto = Object.getPrototypeOf(it); var saved = proto.next;
proto.next = function () { return { done: true, value: undefined }; };
var count = 0; for (var p of m) count++;
proto.next = saved;
for (var p of m) count++;
out.push(count);

var iterationStepsResult = out.join(' ');
