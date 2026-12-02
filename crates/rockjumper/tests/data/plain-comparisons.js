// Comparisons of operands converting to numbers without calls, as values and jumps both ways round,
// then strings and objects.
var plain = [undefined, null, true, false, 0, -0, 1, -1, 2.5, NaN, Infinity];
var bits = '';
for (var round = 0; round < 3; round++) {
  bits = '';
  for (var i = 0; i < plain.length; i++) {
    for (var j = 0; j < plain.length; j++) {
      var a = plain[i], b = plain[j], c = 0;
      if (a < b) c |= 1; if (a <= b) c |= 2; if (a > b) c |= 4; if (a >= b) c |= 8;
      if (!(a < b)) c |= 16; if (!(a <= b)) c |= 32; if (!(a > b)) c |= 64; if (!(a >= b)) c |= 128;
      var v = (a < b) + 2 * (a <= b) + 4 * (a > b) + 8 * (a >= b);
      bits += c.toString(16) + v.toString(16) + ',';
    }
  }
}
var odd = ['2', '', 'x', { valueOf: function () { return 3; } }, [1], [1, 2]], more = '';
for (var i = 0; i < odd.length; i++) for (var j = 0; j < plain.length; j++) more += (odd[i] < plain[j] ? 1 : 0) + (plain[j] <= odd[i] ? 2 : 0) + ',';
var plainComparisonsResult = bits + ' ' + more;
