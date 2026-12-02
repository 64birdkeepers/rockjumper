// `new` of constructors the site cannot name, several at one site, classes, returns of objects
// and primitives, private methods, prototypes replaced, and a constructor that throws.
(function () {
  function A(x) { this.a = x; }
  function B(x) { this.b = x; this.c = x + 1; }
  function C(x) { this.c = x; return { replaced: x }; }
  function D(x) { this.d = x; return 7; }
  class E { constructor(x) { this.e = x; } get twice() { return this.e * 2; } }
  class F { #p() { return 1; } constructor(x) { this.f = x + this.#p(); } }
  class G { g = 5; constructor(x) { this.h = x; } }
  function H(x) { if (x === 777) throw new Error("seven"); this.x = x; }
  const kinds = [A, B, C, D, E, F, G, H];
  let sum = 0, thrown = 0;
  for (let i = 0; i < 400000; i++) {
    const K = kinds[i & 7];
    if (i === 200000) { A.prototype = { fromA: 1 }; B.prototype.bee = 2; }
    let o;
    try { o = new K(i); } catch (e) { thrown++; continue; }
    if (K === A) sum += o.a + (o.fromA || 0);
    else if (K === B) sum += o.b + o.c + (o.bee || 0);
    else if (K === C) sum += o.replaced;
    else if (K === D) sum += o.d;
    else if (K === E) sum += o.twice;
    else if (K === F) sum += o.f;
    else if (K === G) sum += o.g + o.h;
    else sum += o.x;
    if (!(o instanceof K) && K !== C) throw new Error("wrong prototype " + K.name);
  }
  print("sum", sum, "thrown", thrown);
})();
(function () {
  // A bound constructor, a proxy constructor, and an arrow (not a constructor) at one site.
  function P(x) { this.p = x; }
  const bound = P.bind(null, 3);
  const proxied = new Proxy(P, {});
  const arrow = () => 1;
  const kinds = [P, bound, proxied, arrow];
  let s = 0, errors = 0;
  for (let i = 0; i < 100000; i++) {
    try { s += new kinds[i & 3](i).p; } catch (e) { errors++; }
  }
  print("mixed", s, errors);
})();
