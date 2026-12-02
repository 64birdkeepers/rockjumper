// Typed array elements through their windows, every kind and conversion, offsets, resizable,
// detached and BigInt views.
var out = [];
var kinds = [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array];
var values = [0, 1, -1, 127, 128, 255, 256, -129, 32767, 65535, 65536, 2147483647, 2147483648, -2147483649, 4294967296, 1.5, 2.5, -1.5, 254.5, 255.5, NaN, -0, Infinity, -Infinity, 1e300, 0.1];
for (var k = 0; k < kinds.length; k++) {
  var view = new kinds[k](values.length), read = [];
  for (var round = 0; round < 3; round++) for (var v = 0; v < values.length; v++) view[v] = values[v];
  for (var v = 0; v < values.length; v++) read.push(Object.is(view[v], -0) ? '-0' : String(view[v]));
  out.push(kinds[k].name + ':' + read.join(','));
}
var buffer = new ArrayBuffer(64), bytes = new Uint8Array(buffer), words = new Int32Array(buffer, 8, 4), halves = new Uint16Array(buffer, 2);
for (var i = 0; i < 4; i++) words[i] = 0x01020304 * (i + 1);
halves[0] = 0xBEEF;
var seen = [];
for (var i = 0; i < 26; i++) seen.push(bytes[i]);
out.push(seen.join(','), halves.length, words[3], words[4], words[-1]);
words[4] = 9; words[-1] = 9; words[1.5] = 9; words['2'] = 7;
out.push(words[2], words.length, bytes[24]);
var resizable = new ArrayBuffer(8, { maxByteLength: 32 }), tracking = new Int16Array(resizable), fixed = new Int16Array(resizable, 0, 4);
for (var i = 0; i < 8; i++) { tracking[i] = i + 1; fixed[i] = i + 10; }
resizable.resize(16);
tracking[7] = 77; fixed[3] = 33;
out.push(Array.from(tracking).join(','), Array.from(fixed).join(','));
resizable.resize(4);
tracking[1] = 5; fixed[1] = 6;
out.push(String(tracking[1]), String(fixed[1]), tracking.length, fixed.length);
resizable.resize(32);
out.push(Array.from(tracking).join(','), String(fixed[1]));
var source = new Float64Array([1.5, 2.5]);
for (var i = 0; i < 20; i++) source[i & 1] += 1;
var moved = source.buffer.transfer();
source[0] = 4;
out.push(String(source[0]), source.length, new Float64Array(moved)[0]);
var big = new BigInt64Array(2), ubig = new BigUint64Array(2);
for (var i = 0; i < 20; i++) { big[i & 1] = BigInt(i) - 5n; ubig[i & 1] = BigInt(i) - 5n; }
out.push(String(big[0]) + ',' + String(big[1]) + ',' + String(ubig[0]) + ',' + String(ubig[1]));
var heap = new ArrayBuffer(1 << 16), heap8 = new Uint8Array(heap), heap32 = new Int32Array(heap), heapF = new Float32Array(heap), heapD = new Float64Array(heap);
function store(p, x) { heap32[(p + 4) >> 2] = x; heapF[(p + 8) >> 2] = x * 0.5; heapD[(p + 16) >> 3] = x / 3; heap8[p] = x; }
function load(p) { return heap32[(p + 4) >> 2] + heapF[(p + 8) >> 2] + heapD[(p + 16) >> 3] + heap8[p]; }
var total = 0;
for (var round = 0; round < 2000; round++) { store((round * 24) & 0xFFF0, round - 1000); total += load((round * 24) & 0xFFF0); }
out.push(total);
var typedElementsResult = out.join(' | ');
