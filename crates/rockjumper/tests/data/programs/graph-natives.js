// Built-ins compiled code does itself, the Math functions with their edge values and `f.call(t, …)`
// as a call of `f`.
function m(x, y) {
  return Math.sqrt(x) + Math.abs(y) + Math.floor(x / 3) + Math.ceil(y / 7) + Math.trunc(-x / 5)
       + Math.max(x, y) + Math.min(x, -y) + Math.pow(x % 5, 3) + Math.tanh(y / 100) + Math.exp(-x / 1000);
}
function edge(i) {
  var z = i % 2 ? -0 : 0;
  return [1 / Math.max(z, 0), 1 / Math.min(z, 0), Math.max(NaN, i), Math.sqrt(-i - 1), Math.floor("7"), Math.abs(-z)].join();
}
function obj() { return this.k; }
function viaCall(o, a) { return obj.call(o) + Math.max.call(null, a, 3) + obj.call({ k: a }); }
var s = 0, e = "";
for (var i = 1; i < 3000; i++) { s += m(i, i * 1.5 - 700); e = edge(i); s += viaCall({ k: i }, i % 11); }
print(s.toFixed(6), e);
