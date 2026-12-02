// Scopes and closures a compiled body makes, per turn scopes, captured `this`, inner writes and a
// deopt inside a block scope.
function counters(n) {
  var fs = [];
  for (let i = 0; i < n; i++) { let j = i * 2; fs.push(() => i + j); }   // a scope per turn
  var s = 0; for (var k = 0; k < fs.length; k++) s += fs[k](); return s;
}
function Acc(base) { this.base = base; }
Acc.prototype.adder = function (xs) { var sum = 0; xs.forEach((x) => { sum += x + this.base; }); return sum; };
function outer(a) {
  var hits = 0;
  function bump(d) { hits += d; return hits; }
  for (var i = 0; i < 5; i++) bump(i + a);
  { let t = hits; var g = function () { return t * 2 + hits; }; }
  return g() + (a > 1e9 ? 1.5 : 0) + hits;  // the double path deopts in the block's scope
}
var total = 0;
for (var r = 0; r < 3000; r++) {
  total += counters(r % 7) + new Acc(r % 5).adder([1, 2, 3]) + outer(r);
}
print(total, outer(2e9));
