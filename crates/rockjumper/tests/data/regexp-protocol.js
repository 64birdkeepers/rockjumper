// The one-frame `exec` and `test` of untouched expressions, built patterns, subclasses and moving
// `lastIndex`.
var out = [];
var built = [];
for (var i = 0; i < 300; i++) {
  var r = new RegExp('a' + (i & 3), i & 1 ? 'g' : undefined);
  var s = RegExp('b+' + (i & 1), 'gi');
  if (i > 296) built.push(r.source, r.flags, r.lastIndex, s.test('xBB1'), s.lastIndex);
}
out.push(built.join(','));
try { new RegExp('a', 'gg'); } catch (e) { out.push(e.constructor.name); }
try { new RegExp('(', 'g'); } catch (e) { out.push(e.constructor.name); }
class R extends RegExp {}
var sub = new R('a+', 'y');
out.push(sub instanceof R, sub.flags, new RegExp('é+', 'u').test('é'), String(new RegExp('')));
var sticky = /[a-z]+|\d+|\s+/y, text = 'abc 123 de 4', tokens = [];
for (var round = 0; round < 50; round++) {
  tokens = [];
  sticky.lastIndex = 0;
  var m;
  while ((m = sticky.exec(text)) !== null) tokens.push(m[0] + '@' + m.index + '/' + sticky.lastIndex);
}
out.push(tokens.join(' '), sticky.lastIndex);
var global = /o(u)?/g, seen = [];
for (var round = 0; round < 50; round++) {
  seen = [];
  global.lastIndex = 0;
  while (global.test('foo bou zoo')) seen.push(global.lastIndex + ':' + RegExp.lastMatch + ':' + RegExp.$1);
}
out.push(seen.join(' '));
var dates = /(\d{4})-(\d{2})(-(\d{2}))?/, found;
for (var round = 0; round < 100; round++) found = dates.exec('on 2024-01 and');
out.push(found.length, found.index, found.input, found[3] === undefined, found.join('|'), RegExp.$2, RegExp['$&']);
var odd = /x/g;
odd.lastIndex = '1';
out.push(odd.test('axbx'), odd.lastIndex);
odd.lastIndex = { valueOf: function () { return 3; } };
out.push(odd.test('axbx'), odd.lastIndex);
var touched = /t/g;
touched.exec = function (s) { return null; };
out.push(touched.test('t'));
var regexpProtocolResult = out.join(' | ');
