// Closures with a scope object per call, captured and called back.
function counter(start) {
  var n = start;
  return { up: function () { return ++n; }, get: function () { return n; } };
}
var total = 0;
for (var i = 0; i < 200000; i++) {
  var c = counter(i);
  c.up(); c.up(); c.up();
  total += c.get();
}
function adders(count) {
  var out = [];
  for (let i = 0; i < count; i++) out.push(function () { return i; });
  return out;
}
var list = adders(20000);
var sum = 0;
for (var j = 0; j < list.length; j++) sum += list[j]();
print("closures " + total + " " + sum);
