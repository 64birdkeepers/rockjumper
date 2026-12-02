// Compound assignments over numeric array elements, including fractional totals.
function sum(values, count) {
    var total = 0;
    for (var i = 0; i < count; i++) total += values[i & 7];
    return total;
}
var values = [0.25, 1.5, 2.75, 3.5, 4.25, 5.5, 6.75, 7.5];
var total = 0;
for (var round = 0; round < 12; round++) {
    values[round & 7] = round + 0.25;
    total += sum(values, 262144);
}
print('accumulators ' + total);
