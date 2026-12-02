// `s.replace(re, x)` from compiled code (`RuntimeCall::StringReplace`), patterns, functions,
// receivers and replaced protocols.
function run(s, re, x) { return s.replace(re, x); }
var cases = [
  ['a b  c', / /g, ''],
  ['a b  c', / /, '_'],
  ['a.b.c', /\./g, '$&$&'],
  ['key=value', /(\w+)=(\w+)/, '$2=$1'],
  ['uggc://jjj', /\w+/g, function (m) { return m.length; }],
  ['abcabc', 'b', 'X'],
  [new String('a2b2'), /2/g, 'two'],
];
var out = [];
for (var k = 0; k < 400; k++) {
  for (var i = 0; i < cases.length; i++) {
    var c = cases[i];
    var r = run(c[0], c[1], c[2]);
    if (k === 399) out.push(r);
  }
}
var own = /x/g;
own[Symbol.replace] = function (s, x) { return 'own:' + s + ':' + x; };
for (var k = 0; k < 400; k++) var withOwn = run('axa', own, 'y');
out.push(withOwn);
RegExp.prototype[Symbol.replace] = function (s, x) { return 'proto:' + s; };
out.push(run('a b', / /g, ''));
var replaceCallsResult = out.join('|');
