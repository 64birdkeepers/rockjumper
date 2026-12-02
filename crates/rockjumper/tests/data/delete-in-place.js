// Objects used as dictionaries in compiled code, enumeration order across deletes and re-adds,
// accessors and packed layouts.
var deleteInPlaceResult = (function () {
  var log = [];
  var byId = {};
  for (var i = 0; i < 20; i++) byId["c" + i] = i;
  delete byId.c3; delete byId.c10;
  byId.c3 = "again";
  var keys = Object.keys(byId);
  log.push(keys.length === 19, keys[17] === "c19", keys[18] === "c3", keys.indexOf("c10") < 0, byId.c10 === undefined, !("c10" in byId));
  log.push(JSON.stringify(byId).indexOf('"c3":"again"}') > 0);
  var seen = []; for (var k in byId) seen.push(k);
  log.push(seen.join() === keys.join());
  // An accessor deleted from the middle, and a data property after it.
  Object.defineProperty(byId, "acc", { get: function () { return 42; }, configurable: true, enumerable: true });
  byId.after = 1;
  log.push(byId.acc === 42);
  delete byId.acc;
  log.push(byId.acc === undefined, byId.after === 1, Object.getOwnPropertyNames(byId).indexOf("acc") < 0);
  // A sliding window of a hundred keys over two hundred thousand, packed again and again.
  var win = {}, ok = true;
  function read(o, k) { return o[k]; }
  for (var i = 0; i < 200000; i++) {
    win["k" + i] = i;
    if (i >= 100) { delete win["k" + (i - 100)]; ok = ok && read(win, "k" + (i - 100)) === undefined; }
    ok = ok && read(win, "k" + i) === i;
  }
  var left = Object.keys(win);
  log.push(ok, left.length === 100, left[0] === "k199900", left[99] === "k199999");
  // Named reads compiled against the object before a delete.
  var o = {}; for (var i = 0; i < 12; i++) o["p" + i] = i;
  function p5(x) { return x.p5; }
  var s = 0; for (var i = 0; i < 20000; i++) s += p5(o);
  delete o.p5;
  log.push(s === 100000, p5(o) === undefined);
  o.p5 = 7;
  log.push(p5(o) === 7, Object.keys(o)[11] === "p5");
  // Small objects of one layout losing a property from the middle and then their last, the
  // layouts they come to are shared, and what each field held, a double here, still reads.
  function make(i) { return { a: i + 0.5, b: 1, c: "c", d: [i], e: 4 }; }
  function strip(x) { delete x.b; delete x.e; return x; }
  function sum(x) { return x.a + x.d[0]; }
  var t = 0, same = true, first = strip(make(0));
  for (var i = 0; i < 20000; i++) { var x = strip(make(i)); t += sum(x); same = same && Object.keys(x).join() === "a,c,d"; }
  log.push(same, t === 20000 * 19999 + 10000, first.c === "c", !("b" in first), first.e === undefined);
  first.e = 9; first.b = 8;
  log.push(Object.keys(first).join() === "a,c,d,e,b", first.b + first.e === 17);
  // The last property an accessor, and a non-writable one before it that stays so.
  var y = {}; Object.defineProperty(y, "ro", { value: 1, writable: false, configurable: true, enumerable: true });
  Object.defineProperty(y, "get", { get: function () { return 3; }, configurable: true, enumerable: true });
  delete y.get; y.ro = 2;
  log.push(y.get === undefined, y.ro === 1, Object.keys(y).join() === "ro");
  // A new prototype after a delete from the middle, the rebuilt layout packs the slot the delete
  // left, and every value after it moves with its property, read compiled and not.
  var g = {}; for (var i = 0; i < 30; i++) g["g" + i] = i;
  function g20(x) { return x.g20; }
  var r = 0; for (var i = 0; i < 20000; i++) r += g20(g);
  // The first delete makes the layout the object's own, the second is the one made in place.
  delete g.g3; delete g.g7;
  Object.setPrototypeOf(g, { inherited: 1 });
  var all = true; for (var i = 0; i < 30; i++) all = all && (i === 3 || i === 7 ? !(("g" + i) in g) : g["g" + i] === i);
  log.push(r === 400000, all, g20(g) === 20, g.inherited === 1, Object.keys(g).length === 28);
  g.g7 = "back";
  log.push(Object.keys(g)[28] === "g7", g.g29 === 29);
  return log.every(Boolean) ? "delete in place ok" : "delete in place failed " + JSON.stringify(log);
})();
