// `for…of` opening what is no plain array, maps, sets, strings, generators, `arguments`, subclasses
// and iterators with getters or replaced `next`.
var out = [];
var map = new Map([[1, 2], [3, 4]]), set = new Set(['x', 'y']), extra = [1, 2, 3]; extra.label = 'e';
class Stack extends Array {}
var stack = Stack.from([7, 8]);
function* count(n) { for (var i = 0; i < n; i++) yield i; }
function args() { var t = 0; for (var a of arguments) t += a; return t; }
var total = 0, text = '';
for (var round = 0; round < 100; round++) {
  for (var [k, v] of map) total += k * v;
  for (var s of set) text = s;
  for (var c of 'hey') text += c;
  for (var g of count(3)) total += g;
  total += args(1, 2, 3);
  for (var e of extra) total += e;
  for (var t of stack) total += t;
}
out.push(total, text);
var handMade = { [Symbol.iterator]() { var i = 0; return { next: function () { return { value: i, done: i++ >= 2 }; } }; } };
var own = new Map([[5, 5]]); own[Symbol.iterator] = function* () { yield ['own', 1]; };
var getterNext = { [Symbol.iterator]() { var i = 0; return { get next() { return function () { return { value: i, done: i++ >= 1 }; }; } }; } };
var seen = [];
for (var round = 0; round < 3; round++) {
  for (var h of handMade) seen.push(h);
  for (var [ok, ov] of own) seen.push(ok);
  for (var gn of getterNext) seen.push('g' + gn);
}
out.push(seen.join(','));
var mapIteratorPrototype = Object.getPrototypeOf(new Map().entries()), builtinNext = mapIteratorPrototype.next, steps = [];
for (var round = 0; round < 4; round++) {
  if (round === 2) mapIteratorPrototype.next = function () { var r = builtinNext.call(this); if (!r.done) r.value = ['patched', 0]; return r; };
  for (var [pk] of new Map([[round, 0]])) steps.push(pk);
}
mapIteratorPrototype.next = builtinNext;
out.push(steps.join(','));
var iteratorOpenResult = out.join(' ');
