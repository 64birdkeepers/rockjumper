// Write repeated application responses with shared record layouts and mixed text.
// Mutate live values on each pass and check the final response as well as all output lengths.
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
var checksum = 0;
var text = '';
for (var pass = 0; pass < 40; pass++) {
  records[pass].id = 10000 + pass;
  records[pass].active = !records[pass].active;
  text = JSON.stringify(records);
  checksum += text.length + text.charCodeAt(pass * 97);
}
var decoded = JSON.parse(text);
for (var i = 0; i < records.length; i++) {
  if (decoded[i].id !== records[i].id || decoded[i].name !== records[i].name
      || decoded[i].active !== records[i].active || decoded[i].labels.join('|') !== records[i].labels.join('|')) {
    throw new Error('changed JSON response');
  }
}
print('json-write', checksum, decoded[39].id, decoded[1999].position.y);
