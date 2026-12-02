// A parameter nothing writes, read by a closure written out into a hot caller, folds to what the
// call passed. Each wrapper made keeps its own. The four ways a parameter is written without an
// assignment to its own name in its function are not settled: a mapped `arguments`, a direct
// `eval`, a `with`, and a default's closure, and neither is one written by a plain assignment.
var settledParametersResult = (function () {
  "use strict";
  function hide(fn) {
    function wrapped(...args) {
      try {
        return Reflect.apply(fn, this, args);
      } catch (error) {
        throw error;
      }
    }
    return wrapped;
  }
  var plusOne = hide(function (v) { return v + 1; });
  var timesTwo = hide(function (v) { return v * 2; });
  var named = hide(function (v) { return typeof v === "string" ? v.length : -1; });
  function first(n) { return plusOne(n) + timesTwo(n) + named("abc"); }
  var total = 0;
  for (var i = 0; i < 20000; i++) total += first(i);
  // A wrapper made of one more function, its own `fn` read where the others were.
  var minusOne = hide(function (v) { return v - 1; });
  function second(n) { return minusOne(n); }
  for (var k = 0; k < 20000; k++) total += second(k);
  function arrow(x) { return () => x * 3; }
  var threes = [arrow(1), arrow(2), arrow(3)];
  function third() { return threes[0]() + threes[1]() + threes[2](); }
  for (var m = 0; m < 20000; m++) total += third();
  return total;
})();

function sloppyMapped(a) {
  var args = arguments;
  return [function () { return a; }, function (v) { args[0] = v; }];
}
function sloppyEval(a) {
  return [function () { return a; }, function (s) { eval(s); }];
}
function sloppyWith(a) {
  var o = {};
  return [function () { return a; }, function (v) { with (o) { a = v; } }];
}
function withDefault(a, set = (v) => (a = v)) {
  return [function () { return a; }, set];
}
function assigned(a) {
  "use strict";
  return [function () { return a; }, function (v) { a = v; }];
}
var writtenLater = [sloppyMapped, sloppyEval, sloppyWith, withDefault, assigned].map(function (make) {
  var made = make(1);
  var read = made[0];
  function hot() { return read(); }
  var before = 0;
  for (var i = 0; i < 20000; i++) before += hot();
  if (make === sloppyEval) made[1]("a = 2"); else made[1](2);
  var after = 0;
  for (var j = 0; j < 20000; j++) after += hot();
  return make.name + " " + before + " " + after;
});
var settledParametersWritten = writtenLater.join(", ");
