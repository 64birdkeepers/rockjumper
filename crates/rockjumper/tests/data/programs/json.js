// A batch of application records round-tripped through JSON, nested, escaped and non-ASCII, the
// checksum reading both sides.
var records = [];
for (var i = 0; i < 2000; i++) {
  records.push({
    id: i,
    name: 'record-' + i,
    active: i % 3 === 0,
    labels: ['alpha', 'caf\u00e9', '\u65e5\u672c', 'line\n"quoted"'],
    position: {x: i / 8, y: -i / 4},
    optional: i % 2 ? null : 'present'
  });
}
var text = JSON.stringify(records);
var checksum = 0;
for (var pass = 0; pass < 40; pass++) {
  var decoded = JSON.parse(text);
  for (var j = 0; j < decoded.length; j += 17) {
    checksum += decoded[j].id + decoded[j].labels[2].length;
    decoded[j].active = !decoded[j].active;
  }
  var serialized = JSON.stringify(decoded);
  checksum += serialized.length;
}
print('json ' + checksum + ' ' + text.length);
