// One constructor body over several prototypes, as a compiler's syntax node is, every addition
// polymorphic. Then a setter appears on one prototype, then an object is frozen mid-way.
(function () {
  function Node(kind, pos, end) {
    this.pos = pos; this.end = end; this.kind = kind; this.id = 0; this.flags = 0;
    this.parent = undefined; this.original = undefined;
  }
  function make(name) {
    const F = function (kind, pos, end) { Node.call(this, kind, pos, end); };
    F.prototype = { name };
    return F;
  }
  const ctors = [Node, make("token"), make("identifier"), make("source")];
  // Node itself through `new`, the others through `Node.call(this)`.
  let sum = 0;
  for (let i = 0; i < 300000; i++) {
    const K = ctors[i & 3];
    const n = new K(i & 15, i, i + 1);
    sum += n.pos + n.end + n.kind + n.id + (n.parent === undefined ? 1 : 0);
    if (i === 150000) {
      let seen = 0;
      Object.defineProperty(ctors[2].prototype, "flags", { set(v) { seen++; }, get() { return 99; }, configurable: true });
    }
  }
  print("sum", sum);
  const t = new ctors[2](1, 2, 3);
  print("setter respected", t.flags, Object.keys(t).join());
  const frozen = Object.freeze(Object.create(ctors[1].prototype));
  try { Node.call(frozen, 1, 2, 3); print("frozen", Object.keys(frozen).length); } catch (e) { print("threw", e instanceof TypeError); }
})();
(function () {
  "use strict";
  function P(x) { this.a = x; this.b = x; this.c = x; this.d = x; this.e = x; }
  const protos = [{}, { q: 1 }, { r: 2 }];
  let s = 0, refused = 0;
  for (let i = 0; i < 200000; i++) {
    const o = Object.create(protos[i % 3]);
    // Past the change, the addition of `d` over the second prototype is a TypeError in strict code.
    try { P.call(o, i); } catch (e) { refused += e instanceof TypeError ? 1 : 1000; continue; }
    s += o.a + o.e;
    if (i === 100000) Object.defineProperty(protos[1], "d", { value: 5, writable: false });
  }
  print("strict", s, refused);
})();
