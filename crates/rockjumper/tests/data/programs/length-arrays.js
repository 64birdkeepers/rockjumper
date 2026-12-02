// Read changing array lengths across records, including sparse arrays.
function widths(values, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total += values[i & 7].length;
    return total;
}
var values = [[], new Array(1), new Array(3), new Array(8), new Array(13),
              new Array(21), new Array(34), new Array(55)];
var total = 0;
for (var round = 0; round < 12; round++) {
    values[round & 7].length = 100 + round;
    total += widths(values, 262144);
}
print('length-arrays ' + total);
