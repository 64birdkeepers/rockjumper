// A named callee at sites not yet run when the loop compiled, which leave there (`Inlining::Leave`)
// and are inlined by the next compile.
var neverCalledResult = (function () {
  function uint(value) { if (value >= 0) return value; return 4294967296 + value; }
  function wide(a, b, c) { return uint(a) * 3 + uint(b) - uint(c); }
  function sort(values, late) {
    var swaps = 0, sum = 0;
    for (var i = 0; i < values.length; i++) {
      for (var j = i + 1; j < values.length; j++) {
        if (uint(values[j]) < uint(values[i])) { var t = values[i]; values[i] = values[j]; values[j] = t; swaps++; }
        // Reached only once the loop is well under way, and only on the later calls.
        if (late && j > 40) sum = (sum + wide(values[j], -j, i)) % 1000003;
        if (late && i > 60 && uint(-i) > 0) sum = (sum + 7) % 1000003;
      }
    }
    return swaps + ":" + sum;
  }
  var out = [];
  for (var round = 0; round < 12; round++) {
    var values = [];
    for (var k = 0; k < 90; k++) values.push(((k * 7919 + round * 104729) % 2001) - 1000);
    out.push(sort(values, round > 3));
  }
  return out.join(",");
})();
