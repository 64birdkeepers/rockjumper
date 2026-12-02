// Repeated literal construction with a bounded set of live arrays. Keeping the arrays in a
// ring makes allocation observable without letting the live heap grow with the iteration count.
function makeArray(value) {
  return [0, 1, 2, 3, 4, 5, 6, 7, 8, value];
}
var ring = new Array(1024);
var total = 0;
for (var i = 0; i < 300000; i++) {
  var array = makeArray(i);
  ring[i & 1023] = array;
  total += array[9];
}
ring[0][0] = 17;
for (var j = 0; j < ring.length; j++) total += ring[j][0] + ring[j][9];
print("array-literals " + total);
