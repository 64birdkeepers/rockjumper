// Indices wrapping round thirty-two bits, each 16 as an int32 and larger as a sixty-four-bit
// operation.
var out = [];
var bytes = new Uint8Array(64), halves = new Int16Array(64), words = new Int32Array(64), singles = new Float32Array(64), doubles = new Float64Array(64);
var values = [], floats = [];
for (var i = 0; i < 64; i++) { values.push('v' + i); floats.push(i + 0.125); }
function reads(a, b, c, d, e, f) {
  var i = (a + b) | 0, j = Math.imul(c, 2), k = d << 2, l = (e - f) | 0;
  return [bytes[i], halves[j], words[k], singles[l], doubles[i], values[j], floats[k]].join('/');
}
function writes(a, b, e, f, v) {
  var i = (a + b) | 0, l = (e - f) | 0;
  bytes[i] = v; halves[l] = v; words[i] = v; singles[l] = v; doubles[i] = v;
  return [bytes[16], halves[16], words[16], singles[16], doubles[16]].join('/');
}
// A counter round a loop, a quarter of the space a turn, back where it started after four.
function round(start) {
  var i = start;
  for (var n = 0; n < 4; n++) i = (i + 0x40000000) | 0;
  return words[i];
}
var last = '';
for (var turn = 0; turn < 3000; turn++) {
  last = reads(0x7ffffff8, -2147483624, -2147483640, 0x40000004, 8, -8) + ' ' + writes(0x7ffffff8, -2147483624, 8, -8, turn & 127) + ' ' + round(16);
}
out.push(last);
out.join(' ; ')
