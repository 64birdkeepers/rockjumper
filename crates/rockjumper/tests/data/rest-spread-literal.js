// Rest parameters, array spreads and empty object literals made in the chain, in every shape and
// with a replaced iterator.
var out = [];
function f(a, ...rest) { return rest.length * 10 + a; }
function g(...all) { return all.length; }
var arrow = (...xs) => xs.join('');
var holder = { m(x, ...ys) { return ys.concat(x).join(','); } };
class Rested { constructor(first, ...others) { this.n = others.length; this.first = first; } }
var s = 0;
for (var i = 0; i < 3000; i++) s += f(1, 2, 3, i) + g() + g(1) + f(5) + new Rested(i, 1).n;
out.push(s, f(1), f(1, 2, 3), arrow('a', 'b'), holder.m(1, 2, 3), JSON.stringify((function (...r) { return r; })(1, 'a', null)));

var a = [1, 2, 3], holes = [1, , 3], spread = 0;
for (var i = 0; i < 3000; i++) spread += [...a, ...a].length + [0, ...holes].length + [...'ab'].length;
var self = [1, 2]; self = [...self, ...self];
var sparse = []; sparse[5] = 1;
class Listed extends Array {}
var listed = Listed.from([7, 8]);
out.push(spread, JSON.stringify([...holes]), self.join(), [...sparse].length, [...listed, 9].join(), JSON.stringify([...new Set([1, 1, 2])]));

var literals = 0;
for (var i = 0; i < 3000; i++) {
  var o = {};
  o.k = i;
  literals += o.k + Object.keys({ m() { return 1; } }).length + Object.keys({ get g() { return 1; } }).length + Object.keys({ ['c' + (i & 1)]: 1 }).length + Object.keys({ ...o }).length;
}
var noProto = { __proto__: null };
out.push(literals, Object.getPrototypeOf({}) === Object.prototype, Object.getPrototypeOf(noProto), {} === {});

var saved = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 'x'; };
out.push([...a].join(), [0, ...a].join());
Array.prototype[Symbol.iterator] = saved;
out.push([...a].join());

var restSpreadLiteralResult = out.join(' ');
