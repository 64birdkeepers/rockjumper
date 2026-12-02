// A loop over a receiver a derived constructor made, its method looked up once, then a receiver
// reshaped in the loop or no object.
class Base {
  constructor(data) {
    this.data = data;
  }
}
class Rows extends Base {
  constructor(data) {
    super(data);
  }
  get(i) {
    return this.data[i];
  }
}
class Twice extends Base {
  constructor(data) {
    super(data);
  }
  get(i) {
    return this.data[i] * 2;
  }
}
function sum(make, data, n) {
  var view = make(data);
  var size = view.data.length;
  var s = 0;
  for (var round = 0; round < n; round++) {
    for (var k = 0; k < size; k++) s += view.get(k);
  }
  return s;
}
var data = [1, 2, 3, 4, 5, 6, 7, 8];
var rows = function (d) { return new Rows(d); };
var twice = function (d) { return new Twice(d); };
var total = 0;
for (var i = 0; i < 3000; i++) total += sum(i % 3 ? rows : twice, data, 4);

// The receiver reshaped inside the loop, its method moves with it.
function reshaped(n) {
  var view = new Rows([1, 2, 3]);
  var s = 0;
  for (var k = 0; k < n; k++) {
    s += view.get(k % 3);
    if (k === n >> 1) view.get = function (i) { return 100; };
  }
  return s;
}
var shaped = 0;
for (var i = 0; i < 2000; i++) shaped += reshaped(10);

// A receiver read as an object only on one way to the loop.
function maybe(view, flag, n) {
  var s = 0;
  if (flag) s += view.data.length;
  for (var k = 0; k < n; k++) s += typeof view === 'object' && view !== null ? view.get(0) : 1;
  return s;
}
var mixed = 0;
for (var i = 0; i < 3000; i++) mixed += maybe(i % 4 ? new Rows([5]) : i % 8 ? 7 : null, i % 4 !== 0, 3);

var madeReceiverLoopResult = [total, shaped, mixed].join(' ');
