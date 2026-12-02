// Redact fields and normalize whitespace without replacement callbacks or substitutions.
// Captures still update legacy RegExp state, although no result array is requested.
var rows = [];
for (var i = 0; i < 6000; i++) {
    rows.push('user=' + i + ', token=t' + i + ', status=ok');
}
var text = rows.join('\n');
var fields = /(user|token)=([^,\n]+)/g;
var total = 0;
for (var round = 0; round < 12; round++) {
    var redacted = text.replace(fields, 'hidden');
    var compact = redacted.replace(/\s+/g, ' ');
    total += redacted.length + compact.length + compact.charCodeAt(round);
}
var missing = /unavailable=(\d+)/g;
for (var round = 0; round < 100; round++) total += text.replace(missing, '').length;
print('regexp-replace ' + total);
