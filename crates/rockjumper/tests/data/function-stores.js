// Names given to functions as they are made, at polymorphic sites the shared table answers, and a
// sloppy function's `caller` and `arguments`.
function make(i) {
  switch (i % 10) {
    case 0: return function () { return i; };
    case 1: return function () { 'use strict'; return i; };
    case 2: return () => i;
    case 3: return class { m() { return i; } };
    case 4: return function* () { yield i; };
    case 5: return async function () { return i; };
    case 6: return function () { return i; }.bind(null);
    case 7: return { f() { return i; } }.f;
    case 8: { var g = function () {}; g.extra = 1; return g; }
    default: { var h = () => 0; h.a = 1; h.b = 2; return h; }
  }
}
function tag(f, v) {
  f.placeholder = v;
}
function retag(f, v) {
  f.placeholder = v + 1;
}
var sum = 0;
for (var i = 0; i < 6000; i++) {
  var f = make(i);
  tag(f, i);
  retag(f, i);
  sum += f.placeholder;
}

// `caller` and `arguments` written on functions of both kinds, at one site each.
function setCaller(f, v) {
  f.caller = v;
}
function setArguments(f, v) {
  f.arguments = v;
}
var outcomes = {};
for (var i = 0; i < 4000; i++) {
  var fn = i % 2 ? function () {} : function () { 'use strict'; };
  for (var set of [setCaller, setArguments]) {
    var what;
    try {
      set(fn, i);
      what = typeof fn.caller + '/' + typeof fn.arguments;
    } catch (e) {
      what = e.constructor.name;
    }
    var key = (i % 2 ? 'sloppy ' : 'strict ') + set.name + ' ' + what;
    outcomes[key] = (outcomes[key] || 0) + 1;
  }
}
var report = Object.keys(outcomes).sort().map(function (k) { return k + ' ' + outcomes[k]; }).join('; ');

var functionStoresResult = sum + ' | ' + report;
