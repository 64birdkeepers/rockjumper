// Products by small constants read only by bitwise operators wrap (`opt::truncate::wrap_sums`),
// others keep their check.
var wordProductsResult = (function () {
  function word(x) { return (x * 7) & 0xffff; }
  function zero(x) { return 1 / ((x * -3) | 0); }
  function many(x, y) { return (x * 2097151 + y * 2097151 + x * 2097151) | 0; }
  function shifted(x) { return (x * 2000000) >> 3; }
  function signed(x) { var a = x * 3; return a + 1; }
  function negzero(x) { return 1 / (x * 5); }
  function rem(x) { return x % 1000; }
  function remzero(x) { return 1 / (x % 1000); }
  var xs = [0, 1, -1, 16383, -16384, 2147483647, -2147483648, 123456789, -987654321, -1000, 0x7ffff, -0];
  var out = [];
  for (var round = 0; round < 40; round++) {
    for (var k = 0; k < xs.length; k++) {
      var x = xs[k], y = xs[(k + round) % xs.length];
      out.push(word(x), zero(x), many(x, y), shifted(x), signed(x), negzero(x), rem(x), remzero(x));
    }
    out.push(many(2147483647, 2147483647), many(-2147483648, -2147483648));
  }
  return out.slice(-98).join();
})();
