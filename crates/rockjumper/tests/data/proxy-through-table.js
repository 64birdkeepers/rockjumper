// A proxy sharing the null prototype's layout, whose reads must ask its trap rather than the shared
// table.
var dict = Object.create(null);
var p = new Proxy({}, { get(t, k) { return k === 'tag' ? 42 : 'other'; } });
var objs = [];
for (var i = 0; i < 12; i++) {
  var o = {};
  o['k' + i] = i;
  objs.push(o);
}
var got = [];

function read(o) {
  return o.tag;
}
for (var n = 0; n < 20000; n++) read(objs[n % 12]);
for (var n = 0; n < 2000; n++) read(dict);
for (var n = 0; n < 3; n++) got.push(read(p));

function str(o) {
  return o.toString;
}
for (var n = 0; n < 20000; n++) str(objs[n % 12]);
for (var n = 0; n < 2000; n++) str(dict);
for (var n = 0; n < 3; n++) got.push(str(p));

function keyed(o, k) {
  return o[k];
}
for (var n = 0; n < 20000; n++) keyed(objs[n % 12], 'tag');
for (var n = 0; n < 2000; n++) keyed(dict, 'tag');
for (var n = 0; n < 3; n++) got.push(keyed(p, 'tag'));

function has(o, k) {
  return k in o;
}
var hp = new Proxy({}, { has(t, k) { return k === 'tag'; } });
for (var n = 0; n < 20000; n++) has(objs[n % 12], 'tag');
for (var n = 0; n < 2000; n++) has(dict, 'tag');
for (var n = 0; n < 3; n++) got.push(has(hp, 'tag'));

var proxyThroughTableResult = got.join();
