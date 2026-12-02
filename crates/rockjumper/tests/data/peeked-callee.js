// Inside a function, as a CommonJS module's code is, a wrapper whose maker's parameter holds the
// function it calls: written out where a site calls one wrapper alone, its call of that function
// written out as the function's body behind a check of the body. The site later given another
// wrapper of the same maker, wrappers of one function body with other captures, one whose
// function is no function, and a parameter written after it was read.
var peekedCalleeResult = (function () {
  "use strict";
  var log = [];
  function hide(fn) { return function (...args) { return Reflect.apply(fn, this, args); }; }
  function make(fn) { return function (x) { return fn(x); }; }
  var site = hide(function plus(v) { return v + 1; });
  function hot(n) { return site(n); }
  var total = 0;
  for (var i = 0; i < 20000; i++) total += hot(i);
  site = hide(function times(v) { return v * 2; });
  for (var j = 0; j < 20000; j++) total += hot(j);
  log.push(total);
  var adders = [1, 2, 3].map(function (k) { return make(function (v) { return v + k; }); });
  var one = adders[1];
  function third(n) { return one(n); }
  var sum = 0;
  for (var a = 0; a < 20000; a++) sum += third(a);
  one = adders[2];
  for (var b = 0; b < 20000; b++) sum += third(b);
  log.push(sum);
  var broken = hide(42);
  function useBroken(n) { try { return broken(n); } catch (e) { return e.constructor.name; } }
  var names = "";
  for (var c = 0; c < 3000; c++) names = useBroken(c);
  log.push(names);
  function changing(fn) {
    return [function (x) { return fn(x); }, function (next) { fn = next; }];
  }
  var pair = changing(function (v) { return v; });
  function fourth(n) { return pair[0](n); }
  var changed = 0;
  for (var d = 0; d < 20000; d++) changed += fourth(d);
  pair[1](function (v) { return -v; });
  for (var e = 0; e < 20000; e++) changed += fourth(e);
  log.push(changed);
  return log.join(" | ");
})();
