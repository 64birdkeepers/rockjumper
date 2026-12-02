// A store site writing one name under three layouts, inline and spilled, and the truth of strings
// read off their lengths.
function A(x) { this.pos = x; this.a = 1; }
function B(x) { this.b = 2; this.pos = x; }
function C(x) { this.c0 = 0; this.c1 = 1; this.c2 = 2; this.c3 = 3; this.pos = x; }
function step(o, i) { o.pos = o.pos + i; if (!o.flag) o.pos += 1; return o.pos; }
var s = 0, list = [new A(1), new B(2), new C(3)];
for (var i = 0; i < 30000; i++) {
  var o = list[i % 3]; s += step(o, i);
  s += !("" + (i % 5)) ? 1 : 0;   // a string's truth
  s += !(i % 7 ? "x" : "") ? 3 : 0;
}
print(s, list[0].pos, list[1].pos, list[2].pos);
