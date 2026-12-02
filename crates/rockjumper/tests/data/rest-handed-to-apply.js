// A rest parameter handed whole to `Reflect.apply(f, t, rest)` or `f.apply(t, rest)`, in a callee
// written out and in one compiled alone: the call made with the rest's arguments, `this` as
// given, a target that is no function throwing as `apply` throws, a rest given to a call that is
// no `apply` and one both spread and applied, a rest kept and one changed before it is applied,
// and an `apply` replaced after the warm-up.
var restHandedToApplyResult = (function () {
  "use strict";
  var log = [];
  function viaReflect(fn) { return function (...args) { return Reflect.apply(fn, this, args); }; }
  function viaApply(fn) { return function (...rest) { return fn.apply(this, rest); }; }
  function sum() { var s = this == null ? 0 : this.base; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
  var a = viaReflect(sum), b = viaApply(sum);
  var holder = { base: 100, a: a, b: b };
  function given(...rest) { return rest; }
  function both(...rest) { return given(...rest).length + given(1, rest).length; }
  function counted(n) { return a(n, 1) + b(n, 2, 3) + holder.a(n) + holder.b() + both(n, n); }
  var total = 0;
  for (var i = 0; i < 20000; i++) total += counted(i);
  log.push(total);
  // Alone, called from many places with many lengths.
  var lengths = 0;
  for (var j = 0; j < 20000; j++) lengths += a.apply(null, new Array(j % 7).fill(1));
  log.push(lengths);
  var bad = viaReflect(42);
  try { bad(1); } catch (e) { log.push(e.constructor.name + ": " + e.message); }
  var badApply = viaApply({ apply: Function.prototype.apply });
  try { badApply(1); } catch (e) { log.push(e.constructor.name + ": " + e.message); }
  // A rest kept by the call it is given to, and one changed before it is applied, are one array.
  var stored;
  function keep(t, list) { stored = list; return 1; }
  function same(t, list) { return stored === list ? 1 : -1; }
  function kept(...r) { keep(this, r); return same(this, r); }
  function push(t, list) { list.push(9); return 1; }
  function pushed(...r) { push(this, r); return Reflect.apply(sum, null, r); }
  var identity = 0;
  for (var k = 0; k < 20000; k++) identity += kept(k) + pushed(k, 1);
  log.push(identity);
  var saved = Reflect.apply;
  Reflect.apply = function (f, t, list) { return "replaced " + list.length + " " + Array.isArray(list); };
  log.push(counted(1));
  Reflect.apply = saved;
  log.push(counted(2));
  return log.join(" | ");
})();
