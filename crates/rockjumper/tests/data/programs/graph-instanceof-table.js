// `instanceof` from compiled code, table hits and misses, primitives, changed prototypes,
// `Symbol.hasInstance`, bound and proxy.
(function () {
  class A {} class B extends A {} function F() {}
  const values = [new A(), new B(), new F(), 1, "s", null, undefined, {}, [], () => 1];
  const kinds = [A, B, F, Object, Array, Function];
  let hits = 0, errors = 0;
  for (let i = 0; i < 400000; i++) {
    const v = values[i % values.length], k = kinds[(i >> 3) % kinds.length];
    if (v instanceof k) hits++;
    if (i === 100000) F.prototype = Object.create(A.prototype);
    if (i === 150000) A.prototype.extra = 1;
    if (i === 200000) Object.defineProperty(B, Symbol.hasInstance, { value: (x) => typeof x === "number" });
    if (i === 250000) values[2] = new F();
    if (i === 300000) values[7] = new Proxy({}, { getPrototypeOf() { return A.prototype; } });
    if ((i & 65535) === 0) { try { if (v instanceof 5) hits += 1000; } catch (e) { errors++; } }
  }
  const Bound = F.bind(null);
  let bound = 0;
  for (let i = 0; i < 100000; i++) if (values[i % values.length] instanceof Bound) bound++;
  print("instanceof", hits, errors, bound);
})();
