// `a.localeCompare(b)` compiled as the default collation's answer over ASCII, case, accents, `ß`,
// astral characters and odd arguments.
function localeCompares() {
  function cmp(a, b) { return a.localeCompare(b); }
  var words = ['foo1', 'foo10', 'foo2', 'Foo1', 'éclair', 'eclair', 'Zebra', 'apple', 'a b', 'ab', '', 'résumé', 'resume', 'ß', 'ss', '😀', 'z' + 'q'.repeat(20)];
  var sum = 0, weights = 0;
  for (var r = 0; r < 2000; r++) {
    sum = 0;
    weights = 0;
    for (var i = 0; i < words.length; i++) {
      for (var j = 0; j < words.length; j++) {
        var order = cmp(words[i], words[j]);
        sum += order;
        weights += (order + 2) * (i * 31 + j);
      }
    }
    var rope = '';
    for (var k = 0; k < 30; k++) rope += 'k' + k;
    weights += cmp('x', 5) * 7 + cmp('abc', { toString: function () { return 'abd'; } }) * 11 + cmp(rope, rope + 'x') * 13 + cmp(rope, rope);
  }
  return sum + ' ' + weights + ' ' + words.slice().sort(function (a, b) { return a.localeCompare(b); }).join(',');
}
var localeComparesResult = localeCompares();
