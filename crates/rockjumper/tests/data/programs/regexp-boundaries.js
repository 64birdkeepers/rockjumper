// Normalize imported records. Empty matches at the start/end and optional prefixes must keep
// their ordinary global-replacement behavior, including on empty and Unicode whitespace rows.
var records = [];
for (var i = 0; i < 4000; i++) {
  var line = 'record ' + i + ': customer requested the standard delivery option; ' +
             'leave the package at the reception desk and send a confirmation';
  if (i % 7 === 0) line = ' \t\u00a0';
  else if (i % 11 === 0) line = '';
  else if (i % 5 === 0) line += ' \u03a9\ud83d\ude00';
  records.push((i % 3 ? ' \t' : '') + line + (i % 4 ? '\u2028 ' : ''));
}
function normalize(records, turns) {
  var edges = /^\s*|\s*$/g;
  var total = 0;
  for (var round = 0; round < turns; round++) {
    for (var i = 0; i < records.length; i++) {
      var cleaned = records[i].replace(edges, '');
      total += cleaned.length;
      if (cleaned.length) total += cleaned.charCodeAt(cleaned.length - 1);
    }
  }
  return total;
}
print('regexp-boundaries ' + normalize(records, 12));
