// Fixed markers in log batches, present and absent tokens, Latin-1 and UTF-16,
// boolean classification followed by an index-producing search.
var documents = [];
for (var batch = 0; batch < 32; batch++) {
    var lines = [];
    for (var row = 0; row < 64; row++) {
        lines.push('request.start service=worker id=' + (batch * 64 + row)
            + ' status=running region=' + (batch % 2 ? 'Ωmega' : 'west'));
    }
    lines.push(batch % 3 ? 'request.complete service=cache status=OK' : 'ERROR request.failed');
    documents.push(lines.join('\n'));
}
var markers = [/request\.complete/, /service=cache/, /ERROR/, /request\.cancelled/, /Ωmega/u];
function scan(rounds) {
    var total = 0;
    for (var round = 0; round < rounds; round++) {
        for (var i = 0; i < documents.length; i++) {
            for (var m = 0; m < markers.length; m++) {
                if (markers[m].test(documents[i])) total += m + 1;
            }
            total += documents[i].search(/request\.complete/) + 1;
        }
    }
    return total;
}
print('regexp-literals ' + scan(24));
