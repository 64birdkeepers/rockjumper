// `for…of` left at its end and early over iterators with and without `return`, nested, and with a
// `return` that `Object.prototype` gains.
var out = [];
var array = [1, 2, 3, 4], map = new Map([[1, 'a'], [2, 'b']]), set = new Set([5, 6, 7]), sum = 0;
for (var round = 0; round < 100; round++) {
  for (var x of array) sum += x;
  for (var x of array) { if (x === 2) break; sum += x; }
  for (var [k, v] of map) { sum += k; if (k === 1) break; }
  for (var s of set) { if (s === 6) break; sum += s; }
  for (var c of 'abc') { if (c === 'b') break; sum += 1; }
}
out.push(sum);
var closed = 0;
function* gen() { try { yield 1; yield 2; yield 3; } finally { closed++; } }
for (var round = 0; round < 50; round++) for (var g of gen()) if (g === 2) break;
var handMade = { [Symbol.iterator]() { var i = 0; return { next() { return { value: i++, done: i > 5 }; }, return() { closed += 100; return {}; } }; } };
for (var round = 0; round < 10; round++) for (var h of handMade) if (h === 1) break;
out.push(closed);
function firstEven(list) { for (var n of list) if (n % 2 === 0) return n; return -1; }
var evens = 0;
for (var round = 0; round < 100; round++) evens += firstEven([1, 3, 4, 5]) + firstEven([1, 3]);
out.push(evens);
var nested = 0;
outer: for (var a of [1, 2, 3]) for (var b of [1, 2, 3]) { if (b === 2) continue outer; if (a === 3) break outer; nested += a * b; }
out.push(nested);
var calls = 0;
for (var round = 0; round < 40; round++) {
  if (round === 20) Object.prototype.return = function () { calls++; return {}; };
  for (var y of [1, 2, 3]) if (y === 2) break;
}
delete Object.prototype.return;
for (var y of [1, 2, 3]) if (y === 2) break;
out.push(calls);
var iteratorCloseResult = out.join(' ');
