// A rest parameter's array made in compiled code from the caller's words, none, short, every class,
// long, and used afterwards.
var restInPlaceResult = (function () {
  var log = [];
  function rest(a, ...more) { return more; }
  function all(...items) { return items; }
  var sum = 0, o = { k: 1 };
  for (var i = 0; i < 30000; i++) {
    var r = rest(i, 1, 2.5, o, undefined, "s");
    sum += r.length + r[0] + (r[2] === o ? 1 : 0) + (r[3] === undefined ? 1 : 0);
  }
  log.push(sum === 30000 * (5 + 1 + 1 + 1));
  log.push(rest().length === 0 && rest(1).length === 0 && all().length === 0);
  var r = rest(0, 1.5, "x", null);
  log.push(JSON.stringify(r) === '[1.5,"x",null]' && Array.isArray(r));
  r.push(7);
  log.push(r.length === 4 && r[3] === 7);
  var big = []; for (var j = 0; j < 3000; j++) big.push(j);
  var many = all.apply(null, big);
  log.push(many.length === 3000 && many[2999] === 2999);
  var again = all(1, 2, 3);
  log.push(again.length === 3 && again[2] === 3 && again.indexOf(2) === 1);
  var doubles = all(0.5, 1.5);
  log.push(doubles[0] + doubles[1] === 2);
  return log.every(Boolean) ? "rest in place ok" : "rest in place failed " + JSON.stringify(log);
})();
