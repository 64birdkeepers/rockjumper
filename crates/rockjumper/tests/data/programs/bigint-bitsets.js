// Fixed work, update wide membership bitsets and export their low words.
// Signed complements exercise infinite sign extension, including long zero runs.
function updateSets(width, rounds) {
  var mask = (1n << BigInt(width)) - 1n;
  var left = mask / 3n, right = mask / 5n;
  var words = new BigUint64Array(64);
  var fingerprint = 0n;
  for (var i = 0; i < rounds; i++) {
    var bit = 1n << BigInt((i * 97) % width);
    left = ((left << 3n) | bit) & mask;
    right = ((right >> 1n) ^ left) & mask;
    var added = left & ~right;
    var removed = right & ~left;
    var shared = left & right;
    var changed = added | removed;
    if ((changed ^ shared) !== (left | right)) throw new Error('changed membership');
    fingerprint ^= changed;
    words[i & 63] = -fingerprint;
  }
  var checksum = 0n;
  for (var j = 0; j < words.length; j++) checksum ^= words[j];
  return checksum;
}
print('bigint-bitsets', String(updateSets(64, 12000) ^ updateSets(2048, 12000)));
