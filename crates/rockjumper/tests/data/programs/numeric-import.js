// Import delimited numeric columns, validate each converted cell and aggregate the rows against
// values from generation.
var rowCount = 16384;
var passes = 4;

function encodeField(value, kind) {
  var sign = value & 1 ? '-' : '+';
  switch (kind) {
    case 0: return String(value);
    case 1: return sign + value;
    case 2:
      return sign + Math.floor(value / 4) + '.' + ['00', '25', '50', '75'][value & 3];
    case 3: return sign + value + 'e-2';
    case 4: return '0x' + value.toString(16);
    case 5: return '0b' + value.toString(2);
    case 6: return '0o' + value.toString(8);
    default:
      // Include spaces, tabs and nonbreaking spaces used around imported fields.
      return value & 2 ? '\u00a0' + sign + value + '\t' : ' \t' + sign + value + '\u00a0';
  }
}

function expectedField(value, kind) {
  var signed = value & 1 ? -value : value;
  if (kind === 2) return signed / 4;
  if (kind === 3) return signed / 100;
  if (kind === 1 || kind === 7) return signed;
  return value;
}

var expected = [new Float64Array(rowCount), new Float64Array(rowCount), new Float64Array(rowCount)];
var records = new Array(rowCount + 1);
records[0] = 'quantity;net;adjustment';
var expectedSum = 0;
for (var row = 0; row < rowCount; row++) {
  var fields = new Array(3);
  var rowSum = 0;
  for (var column = 0; column < 3; column++) {
    var value = (row * 31 + (row >>> 3) * 7 + column * 97) % 4096;
    var kind = (row + column * 3) & 7;
    fields[column] = encodeField(value, kind);
    var answer = expectedField(value, kind);
    expected[column][row] = answer;
    rowSum += answer;
  }
  records[row + 1] = fields.join(';');
  expectedSum += rowSum;
}
var source = records.join('\n');
records = null;

function importColumns(text, expected, expectedSum, count) {
  var lines = text.split('\n');
  if (lines.length !== count + 1 || lines[0] !== 'quantity;net;adjustment')
    throw new Error('invalid import shape');
  var sum = 0;
  for (var row = 0; row < count; row++) {
    var cells = lines[row + 1].split(';');
    if (cells.length !== 3) throw new Error('invalid field count');
    var quantity = Number(cells[0]);
    var net = +cells[1];
    var adjustment = cells[2] * 1;
    if (quantity !== expected[0][row] || net !== expected[1][row] || adjustment !== expected[2][row])
      throw new Error('converted cell differs from generation arithmetic');
    sum += quantity + net + adjustment;
  }
  if (sum !== expectedSum) throw new Error('import aggregate changed');
  return sum;
}

var aggregate = 0;
for (var pass = 0; pass < passes; pass++) {
  aggregate += importColumns(source, expected, expectedSum, rowCount);
}
print('numeric-import', rowCount, passes, rowCount * passes * 3, aggregate.toFixed(6));
