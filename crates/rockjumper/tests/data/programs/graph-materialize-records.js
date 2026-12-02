// Each map callback creates a private intermediate and returns one custom instance.
function GraphMapRecord(x, y) { this.x = x; this.y = y; }
function projectGraphRecord(value) {
    var a = new GraphMapRecord((value & 255) - 127, ((value * 13) & 255) - 127);
    var b = new GraphMapRecord(a.x * 0.5 + 1, a.y * 0.25 - 2);
    return b;
}
function transformGraphRecords(batches) {
    var input = [];
    for (var i = 0; i < 256; i++) input.push(i + 1);
    var sum = 0;
    for (var batch = 0; batch < batches; batch++) {
        var records = input.map(projectGraphRecord);
        if (records[0].constructor !== GraphMapRecord) throw new Error('prototype');
        for (var j = 0; j < records.length; j++) {
            var record = records[j];
            sum += record.x * record.x + record.y * record.y;
        }
    }
    return sum;
}
var warm = 0;
for (var run = 0; run < 12; run++) warm += transformGraphRecords(4);
print('graph-materialize ' + transformGraphRecords(4096) + ' ' + warm);
