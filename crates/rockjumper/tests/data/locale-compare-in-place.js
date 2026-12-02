// `a.localeCompare(b)` answered in place by compiled code and by the engine, case, accents,
// contractions, ropes and wide strings.
var words = ['foo1', 'foo10', 'foo2', 'foo', 'Foo', 'fOo', 'a', 'A', 'b', '', ' ', 'a b', 'a-b', 'ab', 'a_b', '~', 'z~', 'é', 'e', 'f', 'ea', 'é', 'tab\tx', 'tabx', 'Zebra', 'apple', 'Apple', 'apples', 'co-op', 'coop', 'résumé', 'resume', '日本', '1', '01', '10', 'x'.repeat(20) + 'a', 'x'.repeat(20) + 'b', 'x'.repeat(20), 'L·', 'l', 'll'];
function cmp(a, b) { return a.localeCompare(b); }
var out = [];
for (var round = 0; round < 300; round++) {
  out = [];
  for (var i = 0; i < words.length; i++) {
    for (var j = 0; j < words.length; j++) {
      // A rope and a fresh flat copy of the same text too.
      var b = j % 3 === 0 ? words[j] + '' : j % 3 === 1 ? (words[j] + '!').slice(0, -1) : words[j];
      out.push(cmp(words[i], b));
    }
  }
}
var answer = out.join("");
var localeHash = answer.length + " " + answer.split("").reduce((h, c) => (h * 31 + c.charCodeAt(0)) | 0, 7);
