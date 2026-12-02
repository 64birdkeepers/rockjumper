// What `new` answers from a compiled body, a class's receiver and functions returning objects for
// some arguments.
class P { constructor(x, y) { this.x = x; this.y = y; } sum() { return this.x + this.y; } }
function F(a) { this.a = a; return a > 5 ? {o: a} : 7; }
function G(a) { return a * 2; }
var t = 0, u = 0, v = 0;
for (var i = 0; i < 30000; i++) {
  var p = new P(i, 1); t += p.sum();
  var f = new F(i % 10); u += f.o !== undefined ? f.o : f.a;
  v += G(i) + (new G(i) instanceof G ? 1 : 0);
}
print(t, u, v);
