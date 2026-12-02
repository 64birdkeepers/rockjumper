// Literals filled right after they are made (`Lowering::fill_literal`), double, integer and value
// runs, a hole and an element read back.
function vec(a, b) { return [a[0] + b[0], a[1] * b[1], a[2] - b[2]]; }
function ints(i) { return [i | 0, (i + 1) | 0, (i * 2) | 0, i & 7]; }
function vals(o, s) { return [o, s, o.k, null]; }
function holey(x) { return [x, , x]; }
function read(o) { return [o.x, o.y, o.z]; }
var literalFillResult = (function () {
  var s = 0, t = 0, u = "";
  var a = [1.5, 2, 3], b = [0.5, 4, 1];
  for (var i = 0; i < 3000; i++) {
    var v = vec(a, b); s += v[0] + v[1] + v[2];
    var n = ints(i); t += n[0] + n[1] + n[2] + n[3];
    var w = vals({ k: i }, "s"); u = w[1] + w[2] + (w[0].k === i) + w[3];
    var h = holey(i); t += h.length + (1 in h ? 1 : 0);
    var r = read({ x: i, y: 2, z: 3 }); t += r[0] + r[2];
  }
  var nan = vec([NaN, 0, 0], [0, 0, 0]);
  var odd = read({ y: 2, x: "x", z: 3 });
  return [s, t, u, nan[0], nan.length, odd.join(""), holey(1).join("-"), Object.keys(holey(1)).join("")].join(",");
})();
