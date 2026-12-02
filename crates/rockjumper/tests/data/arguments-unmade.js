// `arguments` read by length and index in hot bodies without mapped parameters, no object made, and
// reads that stop being integer indices.
var argumentsUnmadeResult = (function () {
  var log = [];
  function Pair(car, cdr) { this.car = car; this.cdr = cdr; }
  function list() { var res = null; var a = arguments; for (var i = a.length - 1; i >= 0; i--) res = new Pair(a[i], res); return res; }
  function last() { var res = arguments[arguments.length - 1]; for (var i = arguments.length - 2; i >= 0; i--) res = new Pair(arguments[i], res); return res; }
  function sum() { var a = arguments; var s = 0; for (var i = 0; i < a.length; i++) s += a[i]; return s; }
  function same() { var a = arguments; var n = a.length; return a === arguments ? n : -1; }
  var ok = true;
  for (var i = 0; i < 20000; i++) {
    var l = list(i, 2, 3), c = last(1, i, null);
    ok = ok && l.car === i && l.cdr.cdr.car === 3 && l.cdr.cdr.cdr === null && c.car === 1 && c.cdr.car === i && c.cdr.cdr === null;
    ok = ok && sum(i, 1, 2) === i + 3;
  }
  log.push(ok);
  // An element turns into a string partway through the loop, the sum goes on in the interpreter.
  log.push(sum(1, "x", 3) === "1x3", sum() === 0, list() === null, last(7) === 7, last() === undefined);
  // Inlined in its caller over the arguments' array, an element turns into a string partway through
  // the loop, the interpreter going on with what the local holds.
  function twice(x, y) { return sum(x, y) + "|" + last(x, y).cdr + "|" + list(x, y).cdr.car; }
  var ok2 = true;
  for (var i = 0; i < 20000; i++) ok2 = ok2 && twice(i, 1) === (i + 1) + "|1|1";
  log.push(ok2, twice(1, "x") === "1x|x|x");
  // The index is no integer, the object, made, answers.
  function at(k) { var a = arguments; return a[k]; }
  for (var i = 0; i < 20000; i++) at(0);
  log.push(at(0.5) === undefined, at(0) === 0);
  for (var i = 0; i < 20000; i++) same(i);
  log.push(same(1, 2) === 2);
  return log.every(Boolean) ? "arguments unmade ok" : "arguments unmade failed " + JSON.stringify(log);
})();
