// Fixed work, normalize nullable numeric columns and aggregate their checked rows.
// Sources include binary numeric data, imported decimal text, flags and integer IDs.
function normalizeColumns(size, rounds) {
  var amounts = new Float64Array(size);
  var counts = new Array(size);
  var enabled = new Array(size);
  var ids = new Array(size);
  var expected = 0;
  for (var i = 0; i < size; i++) {
    amounts[i] = (i % 1024) * 0.25;
    counts[i] = i % 4 === 0 ? null : i % 4 === 1 ? String(i % 128) : i % 128;
    enabled[i] = (i & 7) !== 0;
    ids[i] = i % 16 === 0 ? BigInt(i % 256) : i % 256;
    expected += amounts[i] + (i % 4 === 0 ? 0 : i % 128) + ((i & 7) !== 0 ? 1 : 0) + i % 256;
  }
  var total = 0;
  for (var round = 0; round < rounds; round++) {
    var sum = 0;
    for (var row = 0; row < size; row++) {
      sum += Number(amounts[row]) + Number(counts[row]) + Number(enabled[row]) + Number(ids[row]);
    }
    if (sum !== expected) throw new Error('column conversion changed a value');
    total += sum;
  }
  return total;
}
print('number-columns', normalizeColumns(32768, 16));
