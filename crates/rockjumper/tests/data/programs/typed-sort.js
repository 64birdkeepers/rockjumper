// Fixed work, repeated in-place and copying sorts of numeric and BigInt columns.
// Check every sorted output and its permutation checksum, including values above 2^53.
function columnSort(Kind, length, big) {
  var input = new Kind(length);
  var seed = 123456789;
  var expected = 0;
  for (var i = 0; i < length; i++) {
    seed = (Math.imul(seed, 1664525) + 1013904223) | 0;
    input[i] = big ? (BigInt(seed >>> 0) << 32n) + BigInt(i) : seed;
    expected = (expected + Number(big ? input[i] & 0xffffffffn : input[i])) | 0;
  }
  var checksum = 0;
  for (var round = 0; round < 12; round++) {
    var output = round & 1 ? input.toSorted() : input.slice().sort();
    var sum = 0;
    for (var j = 0; j < length; j++) {
      if (j && output[j - 1] > output[j]) throw new Error('unsorted column');
      sum = (sum + Number(big ? output[j] & 0xffffffffn : output[j])) | 0;
    }
    if (sum !== expected) throw new Error('changed column');
    checksum = (checksum + sum) | 0;
  }
  return checksum;
}
var result = columnSort(Uint32Array, 131072, false);
result ^= columnSort(Float64Array, 131072, false);
result ^= columnSort(BigUint64Array, 32768, true);
print('typed-sort', result);
