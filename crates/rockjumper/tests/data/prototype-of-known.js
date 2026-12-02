// The prototype of an object whose layouts a body knows, answered without a call, against what
// changes under it: a prototype set after the body was compiled, a proxy, primitives, nothing,
// and an object with no prototype at all.
var prototypeOfKnownResult = (function () {
  var log = [];
  class A { constructor() { this.e = 1; } }
  class B extends A { constructor() { super(); this.f = 2; } }
  function proto(o) { return o.e !== undefined && Object.getPrototypeOf(o); }
  function reflected(o) { return o.e !== undefined && Reflect.getPrototypeOf(o); }
  function same(o) { return Object.getPrototypeOf(o) === A.prototype ? 1 : 0; }
  var a = new A(), b = new B(), n = 0;
  for (var i = 0; i < 20000; i++) {
    n += proto(i & 1 ? a : b) === (i & 1 ? A.prototype : B.prototype) ? 1 : 0;
    n += reflected(a) === A.prototype ? 1 : 0;
    n += same(a);
  }
  log.push(n);
  // The prototype set after the bodies were compiled.
  var moved = new A();
  Object.setPrototypeOf(moved, B.prototype);
  log.push(proto(moved) === B.prototype, reflected(moved) === B.prototype, same(moved));
  Object.setPrototypeOf(a, null);
  log.push(proto(a) === null, reflected(a) === null, same(a));
  // A proxy with a trap, and one without.
  var trapped = new Proxy(new A(), { getPrototypeOf: function () { return Array.prototype; } });
  var plain = new Proxy(new B(), {});
  log.push(proto(trapped) === Array.prototype, reflected(plain) === B.prototype);
  // Primitives: the object a primitive wraps for one, a refusal for the other.
  log.push(Object.getPrototypeOf(1) === Number.prototype, same("s"));
  var refused = [];
  for (var value of [null, undefined]) {
    try { Object.getPrototypeOf(value); } catch (e) { refused.push(e.constructor.name); }
  }
  try { Reflect.getPrototypeOf(1); } catch (e) { refused.push(e.constructor.name); }
  log.push(refused.join());
  // No prototype at all.
  var bare = Object.create(null);
  bare.e = 5;
  for (var j = 0; j < 2000; j++) n += proto(j & 1 ? bare : b) === null ? 1 : 0;
  log.push(n);
  return log.join(" | ") === "60000 | true | true | 0 | true | true | 0 | true | true | true | 0"
    + " | TypeError,TypeError,TypeError | 61000"
    ? "prototype of known ok" : log.join(" | ");
})();
