// Fixed work, relocate overlapping typed data in both directions, then validate every element.
function relocate(Kind, big, shared) {
  var length = 65536;
  var bytes = (length + 2) * Kind.BYTES_PER_ELEMENT;
  var storage = shared ? new SharedArrayBuffer(bytes) : new ArrayBuffer(bytes);
  var whole = new Kind(storage);
  var view = new Kind(storage, Kind.BYTES_PER_ELEMENT, length);
  whole[0] = big ? 73n : 73;
  whole[length + 1] = big ? 91n : 91;
  for (var i = 0; i < length; i++) view[i] = big ? BigInt(i + 1) : i + 1;
  for (var round = 0; round < 32; round++) {
    view.copyWithin(1, 0, length - 1);
    view.copyWithin(0, 1, length);
  }
  var checksum = 0;
  for (var j = 0; j < length; j++) {
    var expected = j === length - 1 ? length - 1 : j + 1;
    if (Number(view[j]) !== expected) throw new Error('changed copy');
    checksum = (checksum + Number(view[j])) | 0;
  }
  if (Number(whole[0]) !== 73 || Number(whole[length + 1]) !== 91) throw new Error('escaped view');
  return checksum;
}
print('typed-copy',
  relocate(Uint32Array, false, false),
  relocate(Float64Array, false, false),
  relocate(BigUint64Array, true, false),
  relocate(Uint32Array, false, true));
