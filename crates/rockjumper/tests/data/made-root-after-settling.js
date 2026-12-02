// A prototype change after a made tree settled gives a shrunk record a root of its own size.
function MadeRootF() { this.a = 1; }
var madeRootProto = { p: 1 };
var madeRootEarly = [];
for (var madeRootI = 0; madeRootI < 3; madeRootI++) madeRootEarly.push(new MadeRootF());
Object.setPrototypeOf(madeRootEarly[0], madeRootProto);
function madeRootFill(o, i) {
  Object.setPrototypeOf(o, madeRootProto);
  o.b = i; o.c = i + 1; o.d = i + 2; o.e = i + 3; o.f = i + 4; o.g = i + 5;
  return o;
}
var madeRootBad = 0;
var madeRootKept = [];
for (var round = 0; round < 60; round++) {
  var batch = [];
  for (var i = 0; i < 200; i++) batch.push(madeRootFill(new MadeRootF(), i));
  var others = [];
  for (var j = 0; j < 200; j++) others.push({ x: j, y: -j, z: [j] });
  for (var k = 0; k < 200; k++) {
    var o = batch[k];
    if (o.a !== 1 || o.b !== k || o.g !== k + 5) madeRootBad++;
    var n = others[k];
    if (n.x !== k || n.y !== -k || n.z[0] !== k) madeRootBad++;
  }
  if (round % 10 === 0) madeRootKept.push(batch);
}
var madeRootResult = 'bad ' + madeRootBad + ' kept ' + madeRootKept.length;
