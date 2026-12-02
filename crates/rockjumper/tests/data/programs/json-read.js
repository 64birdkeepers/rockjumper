// Read application responses with recurring record layouts and labels. Observe every
// decoded record and keep the source fixed so serialization is outside the repeated work.
var records = [];
for (var i = 0; i < 2000; i++) {
  records.push({id: i, name: 'record-' + i, active: i % 3 === 0,
    labels: ['alpha', 'café', '日本', 'line\n"quoted"'],
    position: {x: i / 8, y: -i / 4}, optional: i % 2 ? null : 'present'});
}
var source = JSON.stringify(records);
var checksum = 0;
for (var pass = 0; pass < 40; pass++) {
  var values = JSON.parse(source);
  for (var i = 0; i < values.length; i++) {
    var row = values[i];
    checksum += row.id + row.name.length + row.labels[2].length + row.position.x;
    if (row.active) checksum += row.position.y;
  }
  values[pass].name = 'modified';
  if (values[(pass + 1) % values.length].name === 'modified') throw new Error('aliased record');
}
print('json-read', checksum, source.length);
