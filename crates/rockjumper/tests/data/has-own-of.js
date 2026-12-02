// `Object.hasOwn(object, key)` at sites compiled code answers itself: own, inherited and missing
// names over many layouts, accessors, symbols, indices, functions, proxies, objects without a
// prototype, keys that convert by running the program, and the values that are no objects, which
// the built-in converts or refuses in its own order.
var hasOwnOfResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  var symbol = Symbol('own'), other = Symbol('other');
  var proto = { inherited: 1 };
  proto[other] = 1;
  var objects = [];
  for (var n = 0; n < 12; n++) {
    var made = Object.create(n & 1 ? proto : null);
    for (var k = 0; k <= n % 5; k++) made['k' + k] = k;
    if (n % 3 === 0) made[symbol] = n;
    if (n % 4 === 0) Object.defineProperty(made, 'got', { get: function () { return 1; } });
    objects.push(made);
  }
  var has = Object.hasOwn;
  function named(o) { return Object.hasOwn(o, 'k2'); }
  function inherited(o) { return Object.hasOwn(o, 'inherited'); }
  function getter(o) { return Object.hasOwn(o, 'got'); }
  function keyed(o, key) { return Object.hasOwn(o, key); }
  function aliased(o, key) { return has(o, key); }
  function applied(o, key) { return Reflect.apply(has, undefined, [o, key]); }
  function round(n) {
    var which = n % 12, o = objects[which];
    expect(named(o), which % 5 >= 2, 'a name');
    expect(inherited(o), false, 'an inherited name');
    expect(getter(o), which % 4 === 0, 'a getter');
    expect(keyed(o, 'k' + (n % 6)), n % 6 <= which % 5, 'a made name');
    expect(keyed(o, symbol), which % 3 === 0, 'a symbol');
    expect(keyed(o, other), false, 'an inherited symbol');
    expect(aliased(o, 'k0'), true, 'through a variable');
    expect(aliased(o, 'toString'), false, 'through a variable, missing');
    expect(applied(o, 'k1'), which % 5 >= 1, 'applied');
  }
  for (n = 0; n < 6000; n++) round(n);

  // Elements, a string's and a typed array's, an array's holes, and a number as the key.
  var list = [1, , 3], bytes = new Uint8Array(4), text = new String('abc');
  for (n = 0; n < 3000; n++) {
    expect(keyed(list, n % 3), n % 3 !== 1, 'an element');
    expect(keyed(list, 'length'), true, 'an array length');
    expect(keyed(bytes, n % 6), n % 6 < 4, 'a typed element');
    expect(keyed(text, n % 5), n % 5 < 3, 'a string object unit');
    expect(keyed(arguments, 0), false, 'arguments, none passed');
  }

  // Functions: `name`, `length` and `prototype`, and a sloppy one's `caller` and `arguments`.
  function plain() {}
  var strict = function () { 'use strict'; };
  var arrow = function () { return 1; }.bind(null);
  function ofFunction(f, key) { return Object.hasOwn(f, key); }
  function ofCaller(f) { return Object.hasOwn(f, 'caller'); }
  function ofName(f) { return Object.hasOwn(f, 'name'); }
  for (n = 0; n < 3000; n++) {
    var f = [plain, strict, arrow, Math.max][n & 3];
    expect(ofName(f), true, 'a function name');
    expect(ofFunction(f, 'length'), true, 'a function length');
    expect(ofFunction(f, 'prototype'), (n & 3) < 2, 'a function prototype');
    expect(ofCaller(f), Object.prototype.hasOwnProperty.call(f, 'caller'), 'a function caller');
    expect(ofFunction(f, 'arguments'), Object.prototype.hasOwnProperty.call(f, 'arguments'),
           'a function arguments');
  }

  // A proxy answers by its trap, each time.
  var asked = 0;
  var proxy = new Proxy({ real: 1 }, {
    getOwnPropertyDescriptor: function (target, key) {
      asked++;
      return Reflect.getOwnPropertyDescriptor(target, key);
    },
  });
  for (n = 0; n < 3000; n++) {
    expect(keyed(proxy, n & 1 ? 'real' : 'unreal'), (n & 1) === 1, 'a proxy');
  }
  expect(asked, 3000, 'the trap ran each time');

  // A name added, removed and added again is seen at once.
  var changing = { fixed: 1 };
  for (n = 0; n < 3000; n++) {
    expect(keyed(changing, 'comes'), false, 'before it is added');
    changing.comes = n;
    expect(keyed(changing, 'comes'), true, 'once added');
    delete changing.comes;
  }

  // A key converts once, before the lookup, and what it does is seen.
  var conversions = 0, growing = {};
  var key = {
    toString: function () {
      conversions++;
      growing.late = 1;
      return 'late';
    },
  };
  for (n = 0; n < 3000; n++) {
    delete growing.late;
    expect(keyed(growing, key), true, 'a key that adds its own name');
  }
  expect(conversions, 3000, 'the key converted once a call');

  // What is no object: a primitive is converted, `null` and `undefined` are refused before the
  // key is converted, at a site that has only seen objects until then.
  function mixed(value, key) { return Object.hasOwn(value, key); }
  for (n = 0; n < 3000; n++) mixed(objects[n % 12], 'k0');
  expect(mixed('abc', 'length'), true, 'a string length');
  expect(mixed('abc', 1), true, 'a string unit');
  expect(mixed('abc', 3), false, 'past a string');
  expect(mixed(7, 'toFixed'), false, 'a number');
  expect(mixed(true, 'valueOf'), false, 'a boolean');
  expect(mixed(symbol, 'description'), false, 'a symbol');
  var converted = 0;
  var counting = { toString: function () { converted++; return 'k0'; } };
  var refused = 0;
  var nothing = [null, undefined];
  for (n = 0; n < 3000; n++) {
    try {
      mixed(nothing[n & 1], counting);
    } catch (error) {
      if (error instanceof TypeError) refused++;
    }
    expect(mixed(objects[n % 12], counting), true, 'an object after a refusal');
    expect(mixed('k', 'length'), true, 'a string after a refusal');
  }
  expect(refused, 3000, 'null and undefined refused');
  expect(converted, 3000, 'no key converted for what was refused');
  expect(mixed.length, 2, 'the site still answers');

  // The built-in replaced is what runs from then on, and put back it answers again.
  function replaced(o) { return Object.hasOwn(o, 'k0'); }
  for (n = 0; n < 3000; n++) replaced(objects[n % 12]);
  var original = Object.hasOwn;
  Object.hasOwn = function () { return 'mine'; };
  expect(replaced(objects[0]), 'mine', 'a replaced built-in');
  Object.hasOwn = original;
  for (n = 0; n < 3000; n++) expect(replaced(objects[n % 12]), true, 'the built-in put back');
  // Fewer and more arguments than two.
  function short(o) { return Object.hasOwn(o); }
  function long(o) { return Object.hasOwn(o, 'k0', 'ignored'); }
  var holding = { undefined: 1 };
  for (n = 0; n < 3000; n++) {
    expect(short(holding), true, 'no key is the name undefined');
    expect(short(objects[0]), false, 'no key, no such name');
    expect(long(objects[n % 12]), true, 'a third argument is ignored');
  }
  return failures.length === 0 ? 'has own of ok' : failures.join('; ');
})();
