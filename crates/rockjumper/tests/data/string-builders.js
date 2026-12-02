// Strings loops build in place in compiled code, and the strings that must not change under it.
var stringBuildersResult = (function () {
  function chars(n) { var s = ''; for (var i = 0; i < n; i++) s += String.fromCharCode(97 + i % 26); return s; }
  function literals(n) { var s = ''; for (var i = 0; i < n; i++) s += 'ab'; return s; }
  function onto(t, n) { var s = ''; for (var i = 0; i < n; i++) s += i == 0 ? t : 'x'; return s; }
  function keeps(n) { var t = chars(40); var s = onto(t, n); return t.length + ':' + s.length + ':' + s.slice(-3) + ':' + t; }
  function emptyFirst(prefix, n) { var s = prefix; for (var i = 0; i < n; i++) s += i == 0 ? '' : 'y'; return s; }
  function keepsPrefix(n) { var p = chars(30); var s = emptyFirst(p, n); return p + '|' + s; }
  function aliased(n) { var s = 'q', t = ''; for (var i = 0; i < n; i++) { t = s; s += 'z'; } return t + '/' + s; }
  function pushed(n) { var s = '', all = []; for (var i = 0; i < n; i++) { all.push(s); s += String.fromCharCode(65 + i % 26); } return all.join(','); }
  function skipping(n) { var s = ''; for (var i = 0; i < n; i++) { if (i % 3 == 0) continue; s += String.fromCharCode(48 + i % 10); } return s; }
  function nested(n) {
    var out = [];
    for (var j = 0; j < 3; j++) { var s = 'k' + j; for (var i = 0; i < n; i++) s += String.fromCharCode(97 + (i + j) % 26); out.push(s); }
    return out.join(';');
  }
  function twice(n) { var a = chars(n); var b = a; for (var i = 0; i < n; i++) b += 'w'; return a.length + ',' + b.length + ',' + a.slice(-2) + b.slice(-2) + a; }
  // The string before the join read only by a call that never ran, a hand-back's frame alone holds
  // it.
  function coldAlias(n, late) { var s = 'c', out = ''; for (var i = 0; i < n; i++) { let t = s; s += 'z'; if (late && i == n - 1) out = t.concat(''); } return out + '/' + s.length; }
  // The same with a condition no test of a value makes, the hand-back after the join, out of the
  // loop, is the only frame that names the old string.
  function coldAt(n, k) { var s = 'c', out = ''; for (var i = 0; i < n; i++) { let t = s; s += 'z'; if (i === k) out = t.concat(''); } return out.length + '/' + s.length; }
  function wide(n, late) { var s = ''; for (var i = 0; i < n; i++) s += i == n - 1 ? late : String.fromCharCode(97 + i % 3); return s; }
  function cases() {
    return [chars(50), literals(20), keeps(30), keepsPrefix(20), aliased(10), pushed(12), skipping(30), nested(20), twice(25), wide(30, 'x'), coldAlias(30, false), coldAt(30, -1)].join('#');
  }
  var reference = cases();
  var same = true;
  for (var r = 0; r < 3000 && same; r++) same = cases() === reference;
  var long = chars(5000);
  var late = [wide(30, 'ā'), wide(30, 7), keeps(1000).length, pushed(40).length, long.length, long.slice(-4), twice(3000).length, coldAlias(30, true), coldAt(30, 29)].join('#');
  return same && late === 'abcabcabcabcabcabcabcabcabcab\u0101#abcabcabcabcabcabcabcabcabcab7#52#819#5000#efgh#3014#c' + 'z'.repeat(29) + '/31#30/31' ? "string builders ok" : "string builders failed " + cases() + " against " + reference + " / " + late;
})();
