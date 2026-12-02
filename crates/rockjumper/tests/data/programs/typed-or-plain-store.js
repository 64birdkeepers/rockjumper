// One element site storing into a typed array and a plain array, as SHA-256's block function does.
function mix(b) {
  for (var c = 0; c < 64; c++) {
    var d;
    if (c < 16) d = b[c];
    else {
      d = b[c + 1 & 15];
      var e = b[c + 14 & 15];
      d = b[c & 15] = ((d >>> 7 ^ d << 25) + (e >>> 17 ^ e << 15) + b[c & 15] + b[c + 9 & 15]) | 0;
    }
  }
  return b;
}
var checksum = 0, words = new Uint32Array(64), floats = new Float64Array(16);
for (var round = 0; round < 3000; round++) {
  for (var k = 0; k < 64; k++) words[k] = (k * 2654435761 + round) >>> 0;
  var plain = [];
  for (var k = 0; k < 16; k++) plain.push(((k + round) * 40503) | 0);
  var view = words.subarray(16 * (round & 3), 16 * ((round & 3) + 1));
  var which = round % 5 === 0 ? plain : round % 7 === 0 ? floats : view;
  if (which === floats) for (var k = 0; k < 16; k++) floats[k] = k + round / 3;
  mix(which);
  for (var k = 0; k < 16; k++) checksum = (checksum * 31 + (which[k] >>> 0) % 1000003) % 1000000007;
}
print(checksum);
