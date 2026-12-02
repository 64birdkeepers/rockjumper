// Additions at polymorphic sites past the record's slots, the spill run made by compiled code's
// call, and objects that may not grow.
function make(i) {
  var o = {};
  o['f' + (i % 12)] = i;
  return o;
}
function grow(o, v) {
  o.a0 = v; o.a1 = v + 1; o.a2 = v + 2; o.a3 = v + 3; o.a4 = v + 4;
  o.a5 = v + 5; o.a6 = v + 6; o.a7 = v + 7; o.a8 = v + 8; o.a9 = v + 9;
  o.b0 = v; o.b1 = v; o.b2 = v; o.b3 = v; o.b4 = v;
  o.b5 = v; o.b6 = v; o.b7 = v; o.b8 = v; o.b9 = v;
}
function total(o) {
  var sum = 0, keys = 0;
  for (var k in o) {
    sum += o[k];
    keys++;
  }
  return [sum, keys];
}

function round(n, sealEvery, inheritEvery) {
  var sum = 0, keys = 0, refused = 0, inherited = 0;
  for (var i = 0; i < n; i++) {
    var o = make(i);
    var heir = null;
    if (i % sealEvery === 0) Object.preventExtensions(o);
    if (i % inheritEvery === 0) heir = Object.create(o);
    grow(o, i);
    var t = total(o);
    sum += t[0];
    keys += t[1];
    if (o.a5 === undefined) refused++;
    if (heir !== null && heir.b9 === o.b9 && heir.a9 === o.a9) inherited++;
  }
  return [sum, keys, refused, inherited].join(':');
}

var megamorphicAdditionsSpillResult = [
  round(8000, Infinity, Infinity),
  round(3000, 7, Infinity),
  round(3000, 7, 11)
].join(' ');
