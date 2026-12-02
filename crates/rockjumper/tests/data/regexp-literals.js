// Regexp literals made in place by compiled code and from the remembered pattern by the
// interpreter, each its own object.
var out = [], count = 0, last;
for (var i = 0; i < 3000; i++) {
  var r = /a(b)?/g;
  r.lastIndex = i & 3;
  if (r.test('xab ab')) count++;
  last = r;
}
out.push(count, last.lastIndex, last.source, last.flags, last instanceof RegExp, Object.prototype.toString.call(last), RegExp.$1);
var keep = [];
for (var i = 0; i < 2000; i++) keep.push(/x+/y);
out.push(keep[0] !== keep[1], keep[1999].sticky, keep[5].exec('xxx')[0], keep[5].lastIndex, keep[6].lastIndex);
function f(s) { return /^[a-z]+$/.test(s) ? s.replace(/[aeiou]/g, '*') : '-'; }
var acc = '';
for (var i = 0; i < 2000; i++) acc = f(i & 1 ? 'hello' : 'H1');
out.push(acc, f('world'));
var y = /q/;
y.extra = 1;
out.push(y.extra, Object.keys(y).join());
var odd = [];
for (var i = 0; i < 400; i++) {
  var z = /z/g;
  z.lastIndex = i & 1 ? 'x' : 1.5;
  odd.push(z.test('zz') + ':' + z.lastIndex);
}
out.push(odd.slice(-2).join(' '));
var regexpLiteralsResult = out.join(',');
