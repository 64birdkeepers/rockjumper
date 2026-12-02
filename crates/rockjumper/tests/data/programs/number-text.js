// Format changing numeric measurements for text output, checking round trips and both
// decimal conversion entry points. Include fractions, large integers and scientific notation.
var values = [];
for (var i = 0; i < 4096; i++) {
  values.push((i - 2048) * 0.123456789012345 * Math.pow(10, (i % 45) - 22));
}
var checksum = 0;
var totalLength = 0;
for (var pass = 0; pass < 24; pass++) {
  var rows = [];
  for (var i = 0; i < values.length; i++) {
    var value = values[i] + pass / 8;
    var text = pass % 2 ? String(value) : value.toString();
    if (Number(text) !== value) throw new Error('numeric text changed the value');
    rows.push(text);
    checksum = (checksum + text.charCodeAt((i + pass) % text.length)) | 0;
  }
  var output = rows.join(',');
  totalLength += output.length;
  checksum = (checksum + output.charCodeAt(pass * 17)) | 0;
}
print('number-text', totalLength, checksum);
