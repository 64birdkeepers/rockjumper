// Fixed work, update an exact 64-bit fingerprint with multiplications and bit mixing.
// Constants occur inside the loop, as they do in masks and integer hash functions.
function fingerprint(seed, rounds) {
  var value = BigInt(seed);
  for (var i = 0; i < rounds; i++) {
    value = ((value ^ (value >> 29n)) * 0x9e3779b97f4a7c15n + 0xbf58476d1ce4e5b9n)
      & 0xffff_ffff_ffff_ffffn;
  }
  return value.toString(16);
}
print('bigint-literals', fingerprint(1, 15000), fingerprint(123456789, 15000));
