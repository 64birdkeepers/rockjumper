'use strict';
// Object.keys of arrays and objects whose elements are a dense run, against what the spec orders:
// indices ascending, then names in the order they were added, holes, symbols and non-enumerable
// properties left out, the same for a run of doubles and for indices past the cached strings.
var objectKeysDenseResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    var a = JSON.stringify(got), b = JSON.stringify(want);
    if (a !== b) failures.push(what + ': ' + a + ' !== ' + b);
  }
  for (var round = 0; round < 3; round++) {
    expect(Object.keys([10, 20, 30]), ['0', '1', '2'], 'packed');
    expect(Object.keys([1.5, 2.5]), ['0', '1'], 'doubles');
    var holey = [1, , 3]; // eslint-disable-line no-sparse-arrays
    expect(Object.keys(holey), ['0', '2'], 'holey');
    var holeyDoubles = [1.5, , 3.5]; // eslint-disable-line no-sparse-arrays
    expect(Object.keys(holeyDoubles), ['0', '2'], 'holey doubles');
    var named = [1, 2];
    named.extra = 'x';
    named[Symbol('s')] = 1;
    Object.defineProperty(named, 'hidden', { value: 1, enumerable: false });
    expect(Object.keys(named), ['0', '1', 'extra'], 'named');
    var hiddenIndex = [1, 2, 3];
    Object.defineProperty(hiddenIndex, 1, { value: 2, enumerable: false });
    expect(Object.keys(hiddenIndex), ['0', '2'], 'non-enumerable index');
    expect(Object.keys(Object.freeze([4, 5])), ['0', '1'], 'frozen');
    var big = [];
    for (var i = 0; i < 1500; i++) big.push(i);
    var keys = Object.keys(big);
    expect([keys.length, keys[0], keys[999], keys[1499]], [1500, '0', '999', '1499'], 'large');
    var obj = { b: 1, a: 2 };
    obj[1] = 'one';
    obj[0] = 'zero';
    expect(Object.keys(obj), ['0', '1', 'b', 'a'], 'object with elements');
    var mixed = { 2: 'x', name: 'n' };
    mixed[0] = 'y';
    expect(Object.keys(mixed), ['0', '2', 'name'], 'object with elements added later');
    expect(Object.keys([]), [], 'empty');
    expect(Object.keys('ab'), ['0', '1'], 'string');
    expect(Object.keys(new Uint8Array(2)), ['0', '1'], 'typed array');
    var args = (function () { return arguments; })(7, 8);
    expect(Object.keys(args), ['0', '1'], 'arguments');
  }
  return failures.length === 0 ? 'object keys ok' : failures.slice(0, 5).join('; ');
})();
