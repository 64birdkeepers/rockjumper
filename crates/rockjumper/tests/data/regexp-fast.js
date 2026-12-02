// `exec` and `test` searched by compiled code (`RuntimeCall::RegExpExec`), `lastIndex` per flag,
// groups, statics and long subjects.
function regexpFast() {
  var out = [];
  var subjects = ['xxabbbcx', 'abc', 'zzz', '', 'a\u{1F0A1}\u{1F0A1}b', 'ab@cd ef@gh', 'q'.repeat(200) + 'abc'];
  var patterns = [/ab+c/, /ab+c/g, /ab+c/y, /^ab/, /(a)(b)?c/g, /\u{1F0A1}+/u, /\u{1F0A1}+/gu, /x*/g,
                  /[^a]/, /(\w+)@(\w+)/g, /(\w+)@(\w+)/, /\w+\s/g, /c$/g, /./gu];
  var sum = 0, text = '';
  for (var k = 0; k < 300; k++) {
    for (var p = 0; p < patterns.length; p++) {
      var re = patterns[p];
      for (var s = 0; s < subjects.length; s++) {
        re.lastIndex = k % 4;
        var t = re.test(subjects[s]);
        var after = re.lastIndex;
        re.lastIndex = k % 4;
        var m = re.exec(subjects[s]);
        var afterExec = re.lastIndex;
        re.lastIndex = k % 4;
        var w = subjects[s].match(re);
        sum += (t ? 1 : 0) + after + afterExec + re.lastIndex + (m ? m.index + m[0].length + m.length : 0) + (w ? w.length + (w.index | 0) : 0);
        if (k === 299) text += (m ? m[0] + '|' + (m[1] === undefined ? '-' : m[1]) + '|' + RegExp.lastMatch : '.') + ';';
      }
    }
  }
  out.push(sum, text);
  // `match` of something not a regular expression, and of one whose layout is another.
  var other = /ab/; other.extra = 1;
  var odd = 0;
  for (var q = 0; q < 300; q++) {
    odd += ('xxab'.match('a') || []).length + ('xxab'.match(other) || []).length + ('xxab'.match(q % 2 ? /b/ : 'x') || []).length;
  }
  out.push(odd);
  // A `lastIndex` read by `valueOf`, which compiled code leaves to the engine.
  var calls = 0, g = /b/g, seen = [];
  for (var i = 0; i < 200; i++) {
    g.lastIndex = { valueOf: function () { calls++; return 1; } };
    seen.push(g.test('abcb') ? g.lastIndex : -1);
  }
  out.push(calls, seen.slice(0, 3).join(','));
  // `lastIndex` inside a pair names the pair, in unicode mode only.
  var u = /\u{1F0A1}/gu, nu = /\uDCA1/g, r = [];
  for (var j = 0; j < 200; j++) {
    u.lastIndex = 1; nu.lastIndex = 1;
    r[0] = u.exec('\u{1F0A1}x'); r[1] = u.lastIndex; r[2] = nu.exec('\u{1F0A1}x'); r[3] = nu.lastIndex;
  }
  out.push((r[0] && r[0].index) + ',' + r[1] + ',' + (r[2] && r[2].index) + ',' + r[3]);
  return out.join(' ');
}
var regexpFastResult = regexpFast();
