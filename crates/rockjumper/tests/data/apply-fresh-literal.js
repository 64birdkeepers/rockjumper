// `f.apply(t, [a, b])` of an unseen array literal as `f.call(t, a, b)`, and literals changed,
// holed, spread or seen before the call.
const applyLoopedSame = (x) => x;
function applyLooped(v) { for (var l = [], j = 0; j < 1; j++) l.push(v); return applyLoopedSame.apply(null, l); }
var applyFreshLiteralResult = (function () {
  var log = [];
  var has = Object.prototype.hasOwnProperty;
  function pair(a, b) { return this.base + (a === undefined ? 0 : a) * 10 + (b === undefined ? 0 : b); }
  function own(o, k) { return Object.prototype.hasOwnProperty.apply(o, [k]) && has.apply(o, [k]); }
  function two(t, a, b) { return pair.apply(t, [a, b]); }
  function pushed(t, a) { var l = [a]; l.push(5); return pair.apply(t, l); }
  var kept;
  function nested(t, a) { var l = [a]; kept = [l]; kept[0][0] = 9; return pair.apply(t, l); }
  function holed(t, a) { return pair.apply(t, [, a]); }
  function spread(t, xs) { return pair.apply(t, [1, ...xs]); }
  function leading(t) { return pair.apply(t, [3, 4]); }
  function looped(t, a) { for (var l = [], j = 0; j < 1; j++) l.push(a); return pair.apply(t, l); }
  function gathered(t, a) { for (var l = [], j = 0; j < 2; j++) l[j] = a + j; return pair.apply(t, l); }
  function branched(t, a, c) { var l = [a]; if (c) l.push(4); return pair.apply(t, l); }
  var t = { base: 1000 }, o = { x: 1 };
  var sum = 0, owned = 0;
  for (var i = 0; i < 20000; i++) {
    if (own(o, "x") && !own(o, "toString")) owned++;
    sum += two(t, i & 7, 2) + pushed(t, 1) + nested(t, 1) + leading(t);
    if (holed(t, 3) !== 1003 || spread(t, [7]) !== 1017) sum = NaN;
    if (looped(t, 1) !== 1010 || gathered(t, 2) !== 1023 || branched(t, 3, i & 1) !== (i & 1 ? 1034 : 1030)) sum = NaN;
  }
  var lost = 0;
  for (var i = 0; i < 20000; i++) {
    var v = { i: i };
    if (applyLooped(v) !== v) lost++;
  }
  log.push(lost === 0);
  log.push(owned === 20000);
  var expected = 0;
  for (var i = 0; i < 20000; i++) expected += (1000 + (i & 7) * 10 + 2) + 1015 + 1090 + 1034;
  log.push(sum === expected);
  var apply = Function.prototype.apply, seen = 0;
  Function.prototype.apply = function (thisArg, list) { seen++; return apply.call(this, thisArg, list); };
  log.push(two(t, 1, 1) === 1011 && own(o, "x") === true && seen === 3);
  Function.prototype.apply = apply;
  log.push(two(t, 2, 0) === 1020);
  return log.every(Boolean) ? "apply fresh literal ok" : "apply fresh literal failed " + JSON.stringify(log);
})();
