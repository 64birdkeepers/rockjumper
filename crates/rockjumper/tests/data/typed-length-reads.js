// A typed array's `length` read from the learned line (`Learned::ViewLength`), every kind,
// subclasses and resizing.
var out = [];
function lengthOf(a) { return a.length; }
function localLength(a) { var b = a; return b.length; }
function isEmpty(a) { return 0 === a.length; }
var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array];
var sum = 0;
for (var round = 0; round < 200; round++) {
  for (var k = 0; k < kinds.length; k++) {
    var view = new kinds[k](k + round % 3);
    sum += lengthOf(view) + localLength(view) + (isEmpty(view) ? 1000 : 0);
  }
}
out.push(sum);
class Bytes extends Uint8Array { count() { return this.length; } }
var bytes = new Bytes(7), seen = 0;
for (var i = 0; i < 100; i++) seen += bytes.count() + lengthOf(bytes);
out.push(seen);
var resizable = new ArrayBuffer(8, { maxByteLength: 64 }), tracking = new Int16Array(resizable), fixed = new Int16Array(resizable, 0, 4);
var sizes = [];
for (var i = 0; i < 50; i++) { lengthOf(tracking); lengthOf(fixed); }
resizable.resize(32); sizes.push(lengthOf(tracking), lengthOf(fixed));
resizable.resize(4); sizes.push(lengthOf(tracking), lengthOf(fixed));
out.push(sizes.join(','));
var source = new Uint32Array(10);
for (var i = 0; i < 50; i++) lengthOf(source);
var moved = source.buffer.transfer();
out.push(lengthOf(source), localLength(source), isEmpty(source), moved.byteLength);
var owned = new Float64Array(3);
for (var i = 0; i < 50; i++) lengthOf(owned);
Object.defineProperty(owned, 'length', { value: 'own' });
out.push(lengthOf(owned));
var moved2 = new Int32Array(5);
for (var i = 0; i < 50; i++) lengthOf(moved2);
Object.setPrototypeOf(moved2, Array.prototype);
out.push(lengthOf(moved2));
var plain = new Uint8Array(9);
for (var i = 0; i < 50; i++) lengthOf(plain);
var TypedArrayPrototype = Object.getPrototypeOf(Uint8Array.prototype);
var builtin = Object.getOwnPropertyDescriptor(TypedArrayPrototype, 'length');
Object.defineProperty(TypedArrayPrototype, 'length', { get: function () { return 'replaced ' + builtin.get.call(this); }, configurable: true });
out.push(lengthOf(plain), localLength(plain), isEmpty(plain));
Object.defineProperty(TypedArrayPrototype, 'length', builtin);
for (var i = 0; i < 50; i++) lengthOf(plain);
out.push(lengthOf(plain), lengthOf([1, 2]), lengthOf('abc'), lengthOf({ length: 'o' }));
var typedLengthResult = out.join(' ');
