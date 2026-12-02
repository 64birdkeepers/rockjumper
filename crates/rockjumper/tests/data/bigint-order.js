// Bigint comparisons read in place from compiled code, signs, lengths, limbs, equality and nought,
// and the bets lost on numbers and objects.
var bigintOrderResult = (function () {
  var values = [0n, 1n, -1n, 2n ** 64n, -(2n ** 64n), 2n ** 64n + 1n, 2n ** 255n - 19n, -(2n ** 255n - 19n),
    (2n ** 255n - 19n) * (2n ** 64n), 18446744073709551615n, -18446744073709551615n, 2n ** 128n + 2n ** 64n];
  function lt(a, b) { return a < b; }
  function le(a, b) { return a <= b; }
  function gt(a, b) { return a > b; }
  function ge(a, b) { return a >= b; }
  function sign(r) { return r >= 0n ? 1 : 0; }
  var wrong = [];
  for (var round = 0; round < 300; round++) {
    for (var i = 0; i < values.length; i++) {
      for (var j = 0; j < values.length; j++) {
        var a = values[i], b = values[j];
        var want = (a < b) + "" + (a <= b) + (a > b) + (a >= b);
        var got = lt(a, b) + "" + le(a, b) + gt(a, b) + ge(a, b);
        if (got !== want && wrong.length < 4) wrong.push(i + "," + j + ":" + got + "/" + want);
      }
      if (sign(values[i]) !== (values[i] >= 0n ? 1 : 0)) wrong.push("sign " + i);
    }
  }
  var late = [lt(1n, 2), lt(3, 2n), ge({ valueOf: function () { return 5n; } }, 4n), le(2n, "3"), gt(1n, 0n)];
  if (JSON.stringify(late) !== "[true,false,true,true,true]") wrong.push("late " + JSON.stringify(late));
  // `p--` of a bigint counter, the old value is its own numeric value, a string, an object and a
  // double met later are converted.
  function count(p) { var k = 0; while (p-- > 0n) k++; return k; }
  function before(x) { var y = x; y--; return y; }
  // `===` of two bigints by their cells, and an order against nought by the sign alone.
  function same(a, b) { return a === b; }
  function signs(n) { return (n < 0 ? "n" : "") + (n > 0 ? "p" : "") + (0 <= n ? "z" : "") + (0 > n ? "m" : "") + (n >= -0 ? "o" : ""); }
  for (var round2 = 0; round2 < 200; round2++) {
    for (var i2 = 0; i2 < values.length; i2++) {
      var copy = values[i2] * 1n + 0n;
      if (!same(values[i2], copy) || same(values[i2], copy + 1n) || same(values[i2], -copy - 1n)) wrong.push("same " + i2);
      var sign = values[i2] < 0n ? "nmo".replace("o", "") : values[i2] === 0n ? "zo" : "pzo";
      if (signs(values[i2]) !== sign) wrong.push("signs " + i2 + " " + signs(values[i2]));
    }
  }
  if (same(1n, 1) || signs(-3) !== "nm" || signs(2) !== "pzo" || signs(0) !== "zo") wrong.push("late signs");
  var counted = 0;
  for (var c = 0; c < 3000; c++) counted += count(BigInt(c & 63));
  var converted = [before(5n), before("7"), before({ valueOf: function () { return 3n; } }), before(2.5)].map(String).join();
  if (counted !== 94276 || converted !== "4,6,2,1.5") wrong.push("count " + counted + " " + converted);
  return wrong.length === 0 ? "bigint order ok" : "bigint order failed " + wrong.join(" ");
})();
