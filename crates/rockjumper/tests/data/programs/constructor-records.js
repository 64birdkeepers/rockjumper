// Ordinary constructor temporaries flow into a scalar consumer in a caller loop.
function VectorRecord(x, y) { this.x = x; this.y = y; }
function vectorRecordEnergy(x, y) {
    var a = new VectorRecord(x, y);
    var b = new VectorRecord(a.x * 0.5 + 1, a.y * 0.25 - 2);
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
print('constructor-records ' + sumVectorRecords(1000000) + ' ' + warm);
