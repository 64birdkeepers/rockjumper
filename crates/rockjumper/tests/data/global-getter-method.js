// `clock.now()` where `clock` is a getter of the global object: the getter written out in the
// caller, the method read of its answer in the same instruction. A hand-back from inside the
// getter, by an add that overflows, reads the method of the getter's answer, and one from the
// read itself, by an answer of another layout, a getter, undefined or a proxy, carries on halfway.
// The getter is called once a call either way.
var step = 1, current;
var plain = { now: function () { return 1; } };
var other = { extra: 0, now: function () { return 2; } };
var viaGetter = { get now() { return function () { return 3; }; } };
var proxied = new Proxy({ now: function () { return 4; } },
  { get: function (t, k) { return k === 'now' ? function () { return 5; } : t[k]; } });
var counted = (function () {
  // Past 2 ** 31 - 1 near the 35000th read, the written-out add overflows inside the getter.
  var n = 2147448647;
  return { read: function () { n += step; return current; }, total: function () { return n; } };
})();
Object.defineProperty(globalThis, 'clock', { configurable: true, get: counted.read });
function tick() { return clock.now(); }
var sum = 0, caught = '';
for (var i = 0; i < 60000; i++) {
  current = i < 40000 ? plain : i < 40100 ? (i % 2 ? other : viaGetter) : i === 40500 ? undefined :
    i > 40600 && i < 40650 ? proxied : plain;
  try { sum += tick(); } catch (e) { caught = e.message; }
}
var globalGetterMethodResult = [sum, counted.total(), caught].join();
