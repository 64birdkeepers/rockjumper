'use strict';
// A typed array's byteOffset and buffer, read hot as properties and through the getters called
// as node's primordials call them: the window's start for every kind, the one buffer each time,
// made once for a view that held its own bytes, zero for a view detached or out of bounds, a
// subclass's own getter where it has one, and a TypeError for anything but a typed array.
var viewOffsetBufferResult = (function () {
  var failures = [];
  function expect(got, want, what) {
    if (got !== want && failures.length < 20) failures.push(what + ': ' + got + ' !== ' + want);
  }
  var proto = Object.getPrototypeOf(Uint8Array.prototype);
  var call = Function.prototype.call;
  var getOffset = call.bind(Object.getOwnPropertyDescriptor(proto, 'byteOffset').get);
  var getBuffer = call.bind(Object.getOwnPropertyDescriptor(proto, 'buffer').get);
  var ab = new ArrayBuffer(4096);
  var views = [
    new Uint8Array(ab, 16, 100), new Uint16Array(ab, 64, 10), new Float64Array(ab, 8, 4),
    new Int32Array(ab), new BigInt64Array(ab, 24, 2), new Uint8Array(ab).subarray(300, 310),
  ];
  var offsets = [16, 64, 8, 0, 24, 300];
  for (var round = 0; round < 5000; round++) {
    for (var i = 0; i < views.length; i++) {
      expect(views[i].byteOffset, offsets[i], 'offset ' + i);
      expect(views[i].buffer, ab, 'buffer ' + i);
      expect(getOffset(views[i]), offsets[i], 'primordial offset ' + i);
      expect(getBuffer(views[i]), ab, 'primordial buffer ' + i);
    }
  }
  // A view that held its own bytes gets one buffer, the same ever after, sharing its bytes.
  var own = new Uint8Array(8), first = null;
  for (var k = 0; k < 5000; k++) {
    var buffer = own.buffer;
    if (first === null) first = buffer;
    expect(buffer, first, 'own buffer the same');
    expect(own.byteOffset, 0, 'own offset');
  }
  new Uint8Array(first)[3] = 7;
  expect(own[3], 7, 'own buffer shares the bytes');
  expect(first.byteLength, 8, 'own buffer length');
  // Detached, and out of bounds on a buffer that shrank.
  var lent = new ArrayBuffer(64), lentView = new Uint8Array(lent, 32, 8);
  for (var k = 0; k < 3000; k++) expect(lentView.byteOffset, 32, 'before detaching');
  lent.transfer();
  for (var k = 0; k < 3000; k++) {
    expect(lentView.byteOffset, 0, 'detached offset');
    expect(lentView.buffer, lent, 'detached buffer');
  }
  var growing = new ArrayBuffer(16, { maxByteLength: 64 });
  var tail = new Uint8Array(growing, 8, 8);
  for (var k = 0; k < 3000; k++) expect(tail.byteOffset, 8, 'in bounds');
  growing.resize(12);
  for (var k = 0; k < 3000; k++) expect(tail.byteOffset, 0, 'out of bounds');
  growing.resize(32);
  expect(tail.byteOffset, 8, 'back in bounds');
  // A subclass inherits the getters, and one that has its own answers with it.
  class Sub extends Uint8Array {}
  class Own extends Uint8Array { get byteOffset() { return -1; } get buffer() { return null; } }
  var sub = new Sub(ab, 40, 4), mine = new Own(ab, 40, 4);
  for (var k = 0; k < 3000; k++) {
    expect(sub.byteOffset, 40, 'subclass offset');
    expect(sub.buffer, ab, 'subclass buffer');
    expect(mine.byteOffset, -1, 'own getter');
    expect(mine.buffer, null, 'own buffer getter');
  }
  // Anything but a typed array throws, as a property and through the getter.
  var thrown = 0;
  var fakes = [Object.create(Uint8Array.prototype), new DataView(ab), {}, 1, ab];
  for (var k = 0; k < 2000; k++) {
    var fake = fakes[k % fakes.length];
    try { getOffset(fake); } catch (e) { if (e instanceof TypeError) thrown++; }
    try { getBuffer(fake); } catch (e) { if (e instanceof TypeError) thrown++; }
  }
  expect(thrown, 4000, 'foreign receivers');
  var inherited = Object.create(Uint8Array.prototype), threw = 0;
  for (var k = 0; k < 2000; k++) {
    try { inherited.byteOffset; } catch (e) { if (e instanceof TypeError) threw++; }
    try { inherited.buffer; } catch (e) { if (e instanceof TypeError) threw++; }
  }
  expect(threw, 4000, 'a plain object over the prototype');
  return failures.length === 0 ? 'view offset buffer ok' : failures.join('\n');
})();
