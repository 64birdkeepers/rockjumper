'use strict';
// A typed array's `byteLength` read at sites that compile it in place, for every kind, subclasses,
// a view moved under another kind's prototype, detached, shrunk and length-tracking buffers, and a
// replaced getter, each answer as the built-in getter gives it.
var typedByteLengthResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want) failures.push(what + ': ' + got + ' !== ' + want);
  }
  function shared(view) { return view.byteLength; }
  var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array,
    Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array];
  for (var k = 0; k < kinds.length; k++) {
    var Kind = kinds[k];
    var own = new Function('view', 'return view.byteLength;');
    for (var i = 0; i < 120; i++) {
      var made = new Kind(i);
      expect(own(made), i * Kind.BYTES_PER_ELEMENT, Kind.name + ' at its own site ' + i);
      expect(shared(made), i * Kind.BYTES_PER_ELEMENT, Kind.name + ' at a shared site ' + i);
    }
  }
  class Bytes extends Uint8Array {}
  class Doubles extends Float64Array {}
  function ofBytes(view) { return view.byteLength; }
  function ofDoubles(view) { return view.byteLength; }
  for (var i = 0; i < 120; i++) {
    expect(ofBytes(new Bytes(i)), i, 'a Uint8Array subclass ' + i);
    expect(ofDoubles(new Doubles(i)), 8 * i, 'a Float64Array subclass ' + i);
  }
  // Another kind under the same prototype answers its own width.
  var moved = new Float64Array(3);
  Object.setPrototypeOf(moved, Bytes.prototype);
  expect(ofBytes(moved), 24, 'a Float64Array under a Uint8Array subclass');
  // Detached, shrunk out of bounds and length-tracking.
  var held = new ArrayBuffer(16);
  var over = new Uint16Array(held, 2, 3);
  function ofOver(view) { return view.byteLength; }
  for (var i = 0; i < 120; i++) expect(ofOver(over), 6, 'before detaching ' + i);
  held.transfer();
  expect(ofOver(over), 0, 'detached');
  var resizable = new ArrayBuffer(16, { maxByteLength: 64 });
  var tracking = new Uint32Array(resizable);
  var fixed = new Uint32Array(resizable, 4, 2);
  function ofTracking(view) { return view.byteLength; }
  function ofFixed(view) { return view.byteLength; }
  for (var i = 0; i < 120; i++) {
    expect(ofTracking(tracking), 16, 'tracking before ' + i);
    expect(ofFixed(fixed), 8, 'fixed before ' + i);
  }
  resizable.resize(40);
  expect(ofTracking(tracking), 40, 'tracking grown');
  resizable.resize(8);
  expect(ofTracking(tracking), 8, 'tracking shrunk');
  expect(ofFixed(fixed), 0, 'fixed out of bounds');
  // The getters called as node's primordials call them, through an uncurried `call`.
  var base = Object.getPrototypeOf(Uint8Array.prototype);
  var uncurry = Function.prototype.bind.bind(Function.prototype.call);
  var getByteLength = uncurry(Object.getOwnPropertyDescriptor(base, 'byteLength').get);
  var getLength = uncurry(Object.getOwnPropertyDescriptor(base, 'length').get);
  function primordialBytes(view) { return getByteLength(view); }
  function primordialLength(view) { return getLength(view); }
  for (var i = 0; i < 120; i++) {
    expect(primordialBytes(new Uint8Array(i)), i, 'primordial byteLength of bytes ' + i);
    expect(primordialLength(new Int32Array(i)), i, 'primordial length ' + i);
    expect(primordialBytes(new Bytes(i)), i, 'primordial byteLength of a subclass ' + i);
  }
  // A wider kind where bytes were bet on, then a view that is none, then a detached one.
  for (var i = 0; i < 120; i++) {
    expect(primordialBytes(new Float64Array(i)), 8 * i, 'primordial byteLength of doubles ' + i);
  }
  var refused = 'none';
  try { primordialBytes({}); } catch (error) { refused = error.constructor.name; }
  expect(refused, 'TypeError', 'a receiver that is no view');
  var gone = new ArrayBuffer(8);
  var overGone = new Uint8Array(gone);
  expect(primordialBytes(overGone), 8, 'before detaching through the primordial');
  gone.transfer();
  expect(primordialBytes(overGone), 0, 'detached through the primordial');
  expect(primordialLength(overGone), 0, 'detached length through the primordial');
  // A replaced getter is the program's.
  var plain = new Uint8Array(5);
  for (var i = 0; i < 120; i++) expect(shared(plain), 5, 'before replacing ' + i);
  Object.defineProperty(base, 'byteLength', { get: function () { return 42; }, configurable: true });
  expect(shared(plain), 42, 'the replaced getter');
  expect(ofBytes(new Bytes(2)), 42, 'the replaced getter through a subclass');
  expect(primordialBytes(plain), 5, 'the primordial keeps the built-in getter');
  return failures.length === 0 ? 'byte length ok' : failures.slice(0, 5).join('; ');
})();
