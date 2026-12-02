// Objects of one small layout losing the same key again and again, as an emitter's table of
// listeners does: the values kept in their places and the keys in order, a field that comes to
// hold a double, a string and an object after the first deletes, a key added back, a layout with
// an accessor, and a prototype losing a key its heir read through it.
var deleteAKeptKeyResult = (function () {
  "use strict";
  var log = [];
  function make(i) {
    var o = { __proto__: null };
    o.end = i;
    o.finish = i + 1;
    o.close = i + 2;
    o.data = i + 3;
    return o;
  }
  var sum = 0;
  var keys = "";
  for (var i = 0; i < 20000; i++) {
    var o = make(i);
    delete o.end;
    sum += o.finish + o.close + o.data;
    if (i === 19999) keys = Object.keys(o).join();
  }
  log.push(sum, keys);
  var mixed = 0;
  var last = [];
  for (var j = 0; j < 20000; j++) {
    var p = make(j);
    if (j > 10000) p.close = j % 3 === 0 ? j + 0.5 : j % 3 === 1 ? "c" + j : { j: j };
    delete p.finish;
    var c = p.close;
    mixed += typeof c === "number" ? c : typeof c === "string" ? c.length : c.j;
    if (j > 19996) last.push(typeof c, Object.keys(p).join("."));
  }
  log.push(mixed, last.join());
  var q = make(1);
  delete q.finish;
  q.finish = 9;
  log.push(Object.keys(q).join(), q.finish, q.data);
  var r = { a: 1, get b() { return 2; }, c: 3 };
  delete r.a;
  log.push(Object.keys(r).join(), r.b, r.c);
  var proto = { x: 1, y: 2, z: 3 };
  var heir = Object.create(proto);
  function readY(o) { return o.y; }
  for (var k = 0; k < 5000; k++) readY(heir);
  delete proto.x;
  log.push(readY(heir), heir.x);
  delete proto.y;
  log.push(readY(heir));
  return log.join(" | ");
})();
