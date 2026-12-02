// node's util.types checks answer in compiled code as their natives do, over every kind of value.
var typeTestNames = [
  'isArgumentsObject', 'isAnyArrayBuffer', 'isArrayBuffer', 'isAsyncFunction', 'isBigIntObject',
  'isBooleanObject', 'isBoxedPrimitive', 'isDate', 'isGeneratorFunction', 'isGeneratorObject',
  'isMap', 'isMapIterator', 'isModuleNamespaceObject', 'isNativeError', 'isNumberObject',
  'isPromise', 'isProxy', 'isRegExp', 'isSet', 'isSetIterator', 'isSharedArrayBuffer',
  'isStringObject', 'isSymbolObject', 'isWeakMap', 'isWeakSet',
];
var typeTestValues = (function () {
  class SubMap extends Map {}
  var revocable = Proxy.revocable(new Map(), {});
  revocable.revoke();
  var map = new Map([[1, 2]]);
  var set = new Set([1]);
  var done = new Map([[1, 1]]).keys();
  done.next();
  done.next();
  return [
    undefined, null, true, 1, -0, NaN, 1.5, 'text', Symbol('s'), 10n,
    {}, [], function () {}, async function () {}, function* () {}, async function* () {},
    (function () { return arguments; })(), (function () { 'use strict'; return arguments; })(),
    new Date(0), /re/g, new Error('e'), new TypeError('t'), Object.create(Error.prototype),
    Object(true), Object(false), Object(0), Object(-1.5), Object(2 ** 31), Object(NaN),
    Object(-0), Object(Infinity), Object(-Infinity), Object(''), Object('s'),
    Object(Symbol.iterator), Object(1n),
    map, set, new WeakMap(), new WeakSet(), new SubMap(), Object.create(Map.prototype),
    map.keys(), map.values(), map.entries(), set.values(), set.entries(), done,
    new Proxy(map, {}), new Proxy({}, {}), revocable.proxy,
    Promise.resolve(1), (async function () {})(), Object.create(Promise.prototype),
    (function* () {})(), (async function* () {})(),
    new ArrayBuffer(1), new SharedArrayBuffer(1), new DataView(new ArrayBuffer(1)),
    new Uint8Array(1), otherRealm.map, otherRealm.date, otherRealm.boxed, otherRealm.iterator,
  ];
})();
// One function per check, so each call site has one callee, the one compiled code may inline.
var typeTestRows = typeTestNames.map(function (name) {
  return new Function('values',
    'var bits = ""; for (var i = 0; i < values.length; i++) bits += ' + name +
    '(values[i]) ? "1" : "0"; return bits;');
});
var typeTestCold = typeTestRows.map(function (row) { return row(typeTestValues); });
for (var typeTestRound = 0; typeTestRound < 300; typeTestRound++) {
  for (var typeTestAt = 0; typeTestAt < typeTestRows.length; typeTestAt++) {
    typeTestRows[typeTestAt](typeTestValues);
  }
}
var typeTestHot = typeTestRows.map(function (row) { return row(typeTestValues); });
var typeTestDiffers = typeTestNames.filter(function (name, at) {
  return typeTestCold[at] !== typeTestHot[at];
});
var typeTestPinned = (function () {
  function hot(name, value) {
    var check = new Function('value', 'return ' + name + '(value);');
    for (var i = 0; i < 300; i++) check(value);
    return check(value) ? 1 : 0;
  }
  class SubMap extends Map {}
  var revocable = Proxy.revocable(new Map(), {});
  revocable.revoke();
  return [
    hot('isMap', new SubMap()), hot('isMap', Object.create(Map.prototype)),
    hot('isMap', new Proxy(new Map(), {})), hot('isProxy', new Proxy(new Map(), {})),
    hot('isProxy', revocable.proxy), hot('isMap', otherRealm.map), hot('isDate', otherRealm.date),
    hot('isStringObject', otherRealm.boxed), hot('isNumberObject', Object(-1.5)),
    hot('isNumberObject', Object(2 ** 31)), hot('isNumberObject', Object('1')),
    hot('isBooleanObject', Object(false)), hot('isBooleanObject', Object(0)),
    hot('isSymbolObject', Object(Symbol())), hot('isBigIntObject', Object(1n)),
    hot('isMapIterator', new Map().keys()), hot('isMapIterator', new Set().values()),
    hot('isSetIterator', new Set().entries()), hot('isSetIterator', otherRealm.iterator),
    hot('isWeakMap', new WeakMap()), hot('isWeakMap', new WeakSet()),
    hot('isNativeError', Object.create(Error.prototype)), hot('isPromise', { then() {} }),
    hot('isDate', 0), hot('isMap', null),
  ].join('');
})();
var typeTestsResult = typeTestDiffers.join() + ' | ' + typeTestPinned + ' | ' +
  typeTestHot.join(' ');
