// Dynamic literal contents exercise grouped initialization without a constant prefix.
function makeValues(value) {
  return [value, value + 1, value + 2, value + 3,
          value + 4, value + 5, value + 6, value + 7];
}
var ring = new Array(1024);
var total = 0;
for (var i = 0; i < 300000; i++) {
  var array = makeValues(i);
  ring[i & 1023] = array;
  total += array[7];
}
ring[0][0] = 17;
for (var j = 0; j < ring.length; j++) total += ring[j][0] + ring[j][7];
print("array-values " + total);
