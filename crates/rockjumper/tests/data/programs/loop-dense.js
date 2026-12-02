// One long invocation reads and writes an already initialized ordinary integer array.
function transform(data, n) {
  var sum = 0;
  for (var i = 0; i < n; i++) {
    var at = i & 4095;
    var value = (data[at] + (i & 255)) & 65535;
    data[at] = value;
    sum = (sum + value) | 0;
  }
  return sum;
}
var data = new Array(4096).fill(0);
for (var i = 0; i < data.length; i++) data[i] = i;
var sum = transform(data, 4000000);
var check = 0;
for (var i = 0; i < data.length; i++) check = (check + data[i]) | 0;
print('loop-dense ' + sum + ' ' + check);
