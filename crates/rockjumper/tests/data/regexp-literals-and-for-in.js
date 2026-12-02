// Regexp literals compiled again with fresh objects and flags, and `for…in` walks ending at chains
// with nothing enumerable.
var out = [];
var source = 'return [/a(b+)c/g, /a(b+)c/i, /a(b+)c/g];';
var first = new Function(source)(), second = new Function(source)();
first[0].lastIndex = 5;
out.push(first[0] !== second[0], second[0].lastIndex, first[0].source === second[0].source, first[1].flags, second[2].exec('xabbcy')[1], first[0].lastIndex);
var made = 0;
for (var i = 0; i < 500; i++) made += new Function('return /x' + (i & 7) + 'y/.test("x' + (i & 7) + 'y") ? 1 : 0;')();
out.push(made);
function keys(o) { var r = []; for (var k in o) r.push(k); return r.join(','); }
var top = { x: 1, y: 2 };
var mid = Object.create(top); Object.defineProperty(mid, 'x', { value: 0, enumerable: false });
var sub = Object.create(mid); sub.z = 3;
out.push(keys(sub));
var big = {}; for (var i = 0; i < 40; i++) big['k' + i] = i; delete big.k3;
var sum = 0; for (var r = 0; r < 500; r++) { for (var k in big) sum += big[k]; }
out.push(sum, keys({ b: 1, a: 2, 1: 3, 0: 4 }));
class C { m() {} } var inst = new C(); inst.f = 1; out.push(keys(inst));
var arr = [1, 2]; arr.extra = 3; out.push(keys(arr));
Object.prototype.leak = 1; out.push(keys({ a: 1 }), keys(sub)); delete Object.prototype.leak; out.push(keys({ a: 1 }));
var withSym = { s: 1 }; withSym[Symbol('x')] = 2; out.push(keys(withSym));
var nullProto = Object.create(null); nullProto.q = 1; out.push(keys(nullProto));
var fn = function () {}; fn.p = 1; out.push(keys(fn));
out.push(keys(new String('ab')));
var regexpForInResult = out.join(' | ');
