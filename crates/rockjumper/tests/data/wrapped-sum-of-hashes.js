// An instruction hash, a sum of `>>> 0` hashes, then a fraction, a double past 2^32, NaN and -0.
function argHash(v) { let r = 7; r += v; r |= 0; return r >>> 0; }
function hash(vals) { let result = 3; for (let v of vals) { result += argHash(v); result |= 0; } return result >>> 0; }
var vals = [1, -5, 0x7fffffff, 0xfffffff0, 12345, -0x80000000, 3000000000];
var out = 0;
for (var k = 0; k < 20000; k++) out = (out + hash(vals) + k) | 0;
var later = [hash([0.5, 2]), hash([2 ** 40, 1]), hash([NaN, 1]), hash([-0, 4])];
var hashResult = out + ',' + later.join(',');
