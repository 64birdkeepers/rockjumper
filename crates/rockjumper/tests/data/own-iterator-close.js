// A program's own iterator under `for…of`, closed only where the loop is left before its end.
var closes = 0;
class Counted {
  constructor(n) { this.n = n; }
  [Symbol.iterator]() { return new CountedIterator(this.n); }
}
class CountedIterator {
  constructor(n) { this.i = 0; this.n = n; }
  next() { return this.i < this.n ? { value: this.i++, done: false } : { value: undefined, done: true }; }
  return() { closes++; return { done: true }; }
}
function ran(n) { var s = 0; for (var x of new Counted(n)) s += x; return s; }
function broke(n) { var s = 0; for (var x of new Counted(n)) { if (x === 2) break; s += x; } return s; }
function skipped(n) { var s = 0; for (var x of new Counted(n)) { if (x % 2) continue; s += x; } return s; }
function threw(n) { try { for (var x of new Counted(n)) { if (x === 1) throw x; } } catch (e) { return e; } return -1; }
var problems = [];
for (var round = 0; round < 3000; round++) {
  var before = closes;
  var sums = [ran(4), skipped(5), ran(0)];
  if (closes !== before) problems.push('closed a loop that ran to its end at ' + round);
  before = closes;
  var left = [broke(5), threw(3)];
  if (closes !== before + 2) problems.push('left without closing at ' + round + ': ' + (closes - before));
  if (sums.join() !== '6,6,0' || left.join() !== '1,1') problems.push('answers ' + sums + ' ' + left);
  if (problems.length) break;
}
var ownIteratorCloseResult = problems.length ? problems.join('; ') : 'own iterator close ok';
