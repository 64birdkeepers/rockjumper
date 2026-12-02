// Object and array literals in compiled code, small and large, nested, grown, computed keys and
// arrays grown by `push`.
function point(x, y) { return { x: x, y: y }; }
function node(t, s, e, extra) { return { type: t, start: s, end: e, loc: { s: s, e: e }, extra: extra, list: [s, e, t] }; }
function dyn(k, v) { var o = {}; o.a = v; var p = { [k]: v, b: 2 }; return o.a + p[k] + p.b; }
function arrays(n) { var a = []; for (var i = 0; i < n; i++) a.push(i); var b = [1, 2, 3, n, n + 1]; return a.length + b[3] + b.length; }
var s = 0;
for (var i = 0; i < 20000; i++) {
  var p = point(i, i + 1); s += p.x + p.y;
  var n = node("T" + (i % 3), i, i + 5, i % 2 ? null : { z: 1 }); s += n.end - n.start + n.loc.e + n.list[2].length + (n.extra ? n.extra.z : 0);
  s += dyn("k" + (i % 4), i) + arrays(i % 9);
}
print(s);
