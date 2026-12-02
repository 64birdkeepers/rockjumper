// A compiled C++ program's heap read and written through global views.
var heap = new ArrayBuffer(1 << 16);
var heap8 = new Int8Array(heap), heapU8 = new Uint8Array(heap), heap16 = new Int16Array(heap);
var heapU16 = new Uint16Array(heap), heap32 = new Int32Array(heap), heapU32 = new Uint32Array(heap);
var heapFloat = new Float32Array(heap), heapDouble = new Float64Array(heap);

function uint(value) {
  if (value >= 0) return value;
  return 4294967296 + value;
}

function bump(sp) {
  var fp = sp >> 2;
  heap32[fp + 1] = (heap32[fp] + 3) | 0;
  return heap32[fp + 1];
}

var table = [bump, function (sp) { heap16[(sp >> 1) + 2] = -7; return 0; }];

// The shape of `sortMinDown`, a loop over halfwords that calls out only in a rare arm.
function sortDown(sp, n) {
  var r4 = sp, s = 0;
  for (var i = 0; i < n; i++) {
    var a = heapU16[(r4 + 2) >> 1];
    var b = heapU16[(r4 - 2) >> 1];
    if (!(uint(a) >= uint(b))) {
      heap16[(r4 + 2) >> 1] = b;
      heap16[(r4 - 2) >> 1] = a;
    } else if ((a & 63) == 7) {
      s = (s + table[a & 1](sp)) | 0;
    }
    s = (s + heapU8[r4 + 1] + heap8[r4 + 3]) | 0;
    r4 = (r4 + 4) & 0x3ffc;
  }
  return s;
}

// Every kind, read and written, with values that wrap, round and do not fit.
function kinds(i, x) {
  heap8[i] = x; heapU8[i + 1] = x; heap16[i] = x; heapU16[i + 1] = x;
  heap32[i] = x; heapU32[i + 1] = x; heapFloat[i] = x * 0.1; heapDouble[i] = x / 3;
  return (heap8[i] + heapU8[i + 1] + heap16[i] + heapU16[i + 1] + heap32[i] + heapFloat[i]) + (heapU32[i + 1] + heapDouble[i]);
}

// One local, two views of different kinds, across a call.
function either(k, sp) {
  var view = (k & 1) ? heap32 : heapFloat;
  var first = view[sp];
  bump(sp << 2);
  return first + view[sp + 1];
}

// Recursion, every activation's record is the same body's.
function depth(n, sp) {
  if (n == 0) return heap32[sp];
  var v = heap32[sp + n];
  return (v + depth(n - 1, sp) + heap32[sp + n]) | 0;
}

// Out of bounds, `undefined` to read, nothing to write.
function edge(v, i) { v[i] = 5; return v[i]; }

for (var i = 0; i < 16384; i++) heap32[i] = (i * 2654435761) | 0;
var checksum = 0, small = new Int32Array(8);
for (var round = 0; round < 400; round++) {
  checksum = (checksum + sortDown(64 + (round & 255) * 4, 200)) | 0;
  for (var k = 0; k < 20; k++) {
    var got = kinds(4096 + k * 4, (round * 7919 + k * 104729) % 1000003 - 500000);
    checksum = (checksum * 31 + Math.floor(got * 1000)) % 1000000007;
    checksum = (checksum + Math.floor(either(k + round, 2000 + k) * 16)) % 1000000007;
  }
  checksum = (checksum + depth(12, 3000 + (round & 15))) | 0;
  var e = edge(small, round % 11);
  checksum = (checksum + (e === undefined ? 17 : e)) | 0;
}
print(checksum);
