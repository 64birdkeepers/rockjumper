// The ranges the optimizing tier works out, at their edges, what wraps must be what the language
// computes, and what can overflow or be -0 must still be caught (`opt::range`).
var rangesResult = (function () {
  var out = [];
  function masked(x, y) { var a = x & 0x3fff, b = y >> 14; return a * b + (a + b); }
  function negzero(x, y) { var a = x & 0xff, b = y >> 20; return 1 / (a * b); }
  function shifted(x) { return ((x >>> 4) * 3) + ((x << 3) >> 3); }
  function counter(n) { var s = 0; for (var i = n - 5; i < n; i++) s = (s + i) | 0; return [s, i]; }
  function down(n) { var s = 0; for (var i = n; i > -2147483646; i -= 1) { s++; if (s > 8) break; } return [s, i]; }
  function guarded(x, n) { if (x < n) return x + 1; return x - 1; }
  function above(x, k) { if (k < x) return x - 1; return x + 1; }
  function rem(x) { var r = x % 7; return r * 300000000; }
  function big(x, y) { return (x & 0xffff) * (y & 0xffff); }
  function over(x) { var a = x | 0; return a + 2147483000; }
  // A counter from nought keeps its lower end, `i % 4` is then never negative, and a product of it
  // by a negative is `-0` at nought, which must still be.
  function lower(n) { var z = 0, s = 0; for (var i = 0; i < n; i++) { var p = (i % 4) * -2; if (p === 0 && 1 / p < 0) z++; s = s + (i % 5) * 3; } return z + ":" + s; }
  function bytes(s) { var h = 0; for (var i = 0; i < s.length; i++) h = h * 31 + s.charCodeAt(i) & 0xfffff; return h; }
  var xs = [0, 1, -1, 16383, 16384, -16384, 2147483647, -2147483648, 123456789, -987654321];
  for (var round = 0; round < 40; round++) {
    for (var k = 0; k < xs.length; k++) {
      var x = xs[k], y = xs[(k + round) % xs.length];
      out.push(masked(x, y), negzero(x, y), shifted(x), guarded(x, y), above(x, y), rem(x), big(x, y), over(x));
    }
    out.push(counter(2147483647).join(":"), counter(-2147483643).join(":"), down(-2147483640).join(":"), bytes("range" + round), lower(10 + round));
  }
  return out.slice(-120).join();
})();
