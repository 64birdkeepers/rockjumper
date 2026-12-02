// Stores through setters whose first write moves the layout, reached through subclasses of several
// layouts.
(function () {
  const out = [];

  class Keeps { set v(x) { this._v = x; } get v() { return this._v; } }
  function keep(o, n) { let s = 0; for (let i = 0; i < n; i++) { o.v = i; s += o.v; } return s; }
  out.push(keep(new Keeps(), 20000));
  let fresh = 0;
  for (let i = 0; i < 3000; i++) fresh += keep(new Keeps(), 3);
  out.push(fresh);

  // One setter, several receiver layouts, the base's accessor through subclasses with fields of
  // their own, made in different orders.
  class Base { set w(x) { this.total = (this.total | 0) + x; } }
  class One extends Base { constructor() { super(); this.a = 1; } }
  class Two extends Base { constructor() { super(); this.b = 2; this.c = 3; } }
  class Three extends Base { constructor() { super(); this.total = 100; } }
  function add(o, x) { o.w = x; return o.total; }
  const bases = [new One(), new Two(), new Three(), new Base()];
  let sum = 0;
  for (let i = 0; i < 40000; i++) sum += add(bases[i & 3], i & 7);
  out.push(sum, bases.map((o) => o.total).join(","));

  // Different setters at one site, one per class.
  class Doubles { set w(x) { this.total = (this.total | 0) + 2 * x; } }
  class Negates { set w(x) { this.total = (this.total | 0) - x; } }
  const mixed = [new One(), new Doubles(), new Negates(), new Two()];
  sum = 0;
  for (let i = 0; i < 40000; i++) sum += add(mixed[i % 4], i & 7);
  out.push(sum, mixed.map((o) => o.total).join(","));

  // A site that met one class's setter a few times and then another's many times, compiled for
  // the second, which must not take the first's receivers for its own.
  class First { set z(x) { this.first = x; } }
  class Second { set z(x) { this.second = -x; } }
  function put(o, x) { o.z = x; }
  const p = new First(), q = new Second();
  for (let i = 0; i < 5; i++) put(p, i);
  for (let i = 0; i < 30000; i++) put(q, i);
  for (let i = 10; i < 20; i++) put(p, i);
  out.push(p.first + "/" + p.second + "/" + q.first + "/" + q.second);

  // The setter replaced, then the prototype reshaped around it, while the site is warm.
  class Swaps { set v(x) { this.seen = x; } }
  function swap(o, x) { o.v = x; return o.seen; }
  const swapped = new Swaps();
  sum = 0;
  for (let i = 0; i < 30000; i++) {
    if (i === 10000) Object.defineProperty(Swaps.prototype, "v", { set(x) { this.seen = -x; }, configurable: true });
    if (i === 20000) Swaps.prototype.other = 1;
    sum += swap(swapped, i);
  }
  out.push(sum);

  // An own field of the same name shadows the setter for one receiver only.
  const shadowed = new Keeps();
  Object.defineProperty(shadowed, "v", { value: 0, writable: true, enumerable: true, configurable: true });
  const plain = new Keeps();
  sum = 0;
  for (let i = 0; i < 20000; i++) {
    const o = i & 1 ? shadowed : plain;
    o.v = i;
    sum += (o._v | 0) + o.v;
  }
  out.push(sum, Object.keys(shadowed).join(","), Object.keys(plain).join(","));

  // A setter that throws for some values, and one that moves its receiver to another prototype.
  class Picky { set v(x) { if (x % 1000 === 999) throw new RangeError("odd " + x); this._v = x; } }
  const picky = new Picky();
  let thrown = 0;
  for (let i = 0; i < 20000; i++) {
    try { picky.v = i; } catch (error) { thrown += error instanceof RangeError ? 1 : 100; }
  }
  out.push(thrown, picky._v);
  const elsewhere = { set v(x) { this.landed = x; } };
  class Moves { set v(x) { this.count = (this.count | 0) + 1; if (this.count === 5) Object.setPrototypeOf(this, elsewhere); } }
  const movers = [];
  for (let i = 0; i < 300; i++) movers.push(new Moves());
  for (let r = 0; r < 10; r++) for (const m of movers) m.v = r;
  out.push(movers.reduce((s, m) => s + m.count + (m.landed | 0), 0));

  // A frozen receiver, the setter runs, its own write fails, silently in sloppy code, and in a
  // class's, which is strict, with a TypeError.
  function Writes() {}
  Writes.prototype = { set v(x) { this._v = x; } };
  class Strict { set v(x) { this._v = x; } }
  const frozen = Object.freeze(new Writes());
  const strict = Object.freeze(new Strict());
  let refused = 0;
  for (let i = 0; i < 10000; i++) {
    frozen.v = i;
    try { strict.v = i; } catch (error) { refused += error instanceof TypeError ? 1 : 100; }
  }
  out.push(typeof frozen._v, refused);

  // A setter on a primitive's prototype, `this` is the primitive in strict code, its wrapper in
  // sloppy code.
  Object.defineProperty(Number.prototype, "tagged", {
    set(x) { "use strict"; Number.prototype.lastTag = typeof this + ":" + (this + x); },
    configurable: true,
  });
  function tag(n) { n.tagged = 1; return Number.prototype.lastTag; }
  let tags = "";
  for (let i = 0; i < 10000; i++) tags = tag(i);
  delete Number.prototype.tagged;
  out.push(tags);

  print(out.join(" | "));
})();
