// Orderings and arithmetic losing their number bet to `undefined`, compiled again to convert
// oddballs in place.
var orderingOddballsResult = (function () {
  var log = [];
  function gt(x) { return x > 0; }
  function le(x, y) { return x <= y; }
  function sub(x) { return x - 1; }
  var i, ok = true;
  for (i = 0; i < 20000; i++) ok = ok && gt(i % 7 - 3 + 0.5) === (i % 7 - 3 + 0.5 > 0) && le(i * 0.5, 3) === (i * 0.5 <= 3);
  log.push(ok);
  var values = [undefined, null, true, false, 1.5, -2, 0, NaN];
  var gts = [false, false, true, false, true, false, false, false];
  var les = [false, true, true, true, false, true, true, false];
  var subs = ["NaN", "-1", "0", "-1", "0.5", "-3", "-1", "NaN"];
  ok = true;
  for (i = 0; i < 40000; i++) {
    var at = i % values.length, v = values[at];
    ok = ok && gt(v) === gts[at] && le(v, 1) === les[at] && String(sub(v)) === subs[at];
  }
  log.push(ok);
  log.push(gt("5") === true, le("b", "a") === false, String(sub("3")) === "2");
  return log.every(Boolean) ? "ordering oddballs ok" : "ordering oddballs failed " + JSON.stringify(log);
})();
