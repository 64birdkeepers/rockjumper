// A typed array stepped by the realm's iterator in `for…of`, every kind, resized or detached
// mid-loop and replaced `next`.
var out = [];
var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
var total = 0;
for (var round = 0; round < 40; round++) {
  for (var k = 0; k < kinds.length; k++) {
    var view = new kinds[k]([1, 2.5, -3, 300, 70000]);
    for (var x of view.values()) total += x;
    for (var x of view) total += x;
  }
}
out.push(total);
var big = new BigInt64Array([1n, -2n, 3n]), bigSum = 0n;
for (var round = 0; round < 40; round++) for (var b of big.values()) bigSum += b;
out.push(String(bigSum));
var said = new Uint8Array([5, 6, 7]);
Object.defineProperty(said, 'length', { value: 1 });
var seen = [];
for (var x of said) seen.push(x);
out.push(seen.join(','));
var resizable = new ArrayBuffer(4, { maxByteLength: 16 }), tracking = new Uint8Array(resizable);
tracking.set([1, 2, 3, 4]);
seen = [];
for (var x of tracking) { seen.push(x); if (seen.length === 2) resizable.resize(8); if (seen.length === 6) resizable.resize(7); }
out.push(seen.join(','));
var fixed = new Uint8Array(resizable, 0, 4);
seen = [];
try { for (var x of fixed) { seen.push(x); if (seen.length === 2) resizable.resize(3); } } catch (e) { seen.push(e.constructor.name); }
out.push(seen.join(','));
var source = new Float64Array([1.5, 2.5, 3.5]);
seen = [];
try { for (var x of source) { seen.push(x); if (seen.length === 2) source.buffer.transfer(); } } catch (e) { seen.push(e.constructor.name); }
out.push(seen.join(','));
class Bytes extends Uint8Array {}
seen = [];
for (var x of new Bytes([9, 8])) seen.push(x);
out.push(seen.join(','));
seen = [];
for (var x of new Int16Array([4, 5]).keys()) seen.push(x);
for (var x of new Int16Array([4, 5]).entries()) seen.push(x.join(':'));
out.push(seen.join(','));
var early = new Uint8Array([1, 2, 3, 4]), iterator = early.values();
for (var x of iterator) if (x === 2) break;
out.push(JSON.stringify(iterator.next()));
var ArrayIteratorPrototype = Object.getPrototypeOf([].values()), builtinNext = ArrayIteratorPrototype.next;
ArrayIteratorPrototype.next = function () { var step = builtinNext.call(this); if (!step.done) step.value *= 10; return step; };
seen = [];
for (var x of new Uint8Array([1, 2])) seen.push(x);
ArrayIteratorPrototype.next = builtinNext;
for (var x of new Uint8Array([1, 2])) seen.push(x);
out.push(seen.join(','));
var typedIterationResult = out.join(' ');
