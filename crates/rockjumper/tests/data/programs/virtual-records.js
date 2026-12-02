// Temporary records pass through an ordinary producer and consumer inside a caller loop.
// Every field contributes to the checked result, only the final Number escapes.
function makeVectorRecord(x, y) {
    return {x: x, y: y};
}
function vectorRecordEnergy(x, y) {
    var a = makeVectorRecord(x, y);
    var b = {x: a.x * 0.5 + 1, y: a.y * 0.25 - 2};
    return b.x * b.x + b.y * b.y;
}
function sumVectorRecords(count) {
    var sum = 0;
    for (var i = 0; i < count; i++) {
        sum += vectorRecordEnergy((i & 255) - 127, ((i * 13) & 255) - 127);
    }
    return sum;
}
var warm = 0;
for (var run = 0; run < 12; run++) warm += sumVectorRecords(512);
print('virtual-records ' + sumVectorRecords(1000000) + ' ' + warm);
