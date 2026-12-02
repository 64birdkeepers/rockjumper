// Generators made in place by their compiled entries, with every argument count, `this`, methods
// and functions made anew each turn.
function generatorMade() {
  function* count(a, b, ...rest) { yield a; yield b; yield rest.length; yield arguments.length; }
  function* plain(a, b) { yield a; yield b; yield arguments.length; }
  function* noargs() { yield this === undefined ? 'u' : typeof this; }
  class Dir { constructor(m) { this.m = m; } * ls() { for (const [k, v] of this.m) yield k + v; } }
  function* many() { yield arguments.length; yield arguments[69]; }
  function make() { return function* inner(x) { yield x; }; }
  var out = [];
  var d = new Dir(new Map([['a', 1], ['b', 2]]));
  for (var i = 0; i < 3000; i++) {
    out = [];
    out.push([...count(1, 2, 3, 4)].join(','), [...plain(1)].join(','), [...plain(1, 2, 3)].join(','), [...noargs()].join(','), [...d.ls()].join(','));
    var big = [];
    for (var j = 0; j < 70; j++) big.push(j);
    out.push([...many(...big)].join(','));
    var g = make();
    out.push([...g(i % 3)].join(','));
    out.push(Object.getPrototypeOf(plain()) === plain.prototype, plain().toString());
    if (i === 2000) plain.prototype = Object.assign(Object.create(Object.getPrototypeOf(plain.prototype)), { mark: 1 });
    out.push(plain().mark);
  }
  return out.join(' ');
}
function generatorsMadePerCall() {
  function enhance(fn) { return function* (a, b) { return yield* fn(a, b); }; }
  function* inner(a, b) { yield a; yield b; return a + b; }
  var sum = 0, bad = 0;
  for (var i = 0; i < 20000; i++) {
    var it = enhance(inner)(i, 1);
    if (it == null || typeof it[Symbol.iterator] !== 'function') { bad++; continue; }
    for (var v of it) sum += v;
  }
  return sum + ',' + bad;
}
var generatorMadeResult = generatorMade() + ' ' + generatorsMadePerCall();
