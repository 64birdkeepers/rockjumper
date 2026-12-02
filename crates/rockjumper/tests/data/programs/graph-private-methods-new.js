// `new` of classes with private methods compiled, the method the same function on every instance,
// brand checks, a getter and a constructor returning another object.
(function () {
  class Vector {
    #x; #y; #z;
    constructor(x, y, z) { this.#x = x; this.#y = y; this.#z = z; }
    #magnitude() { return Math.sqrt(this.#x * this.#x + this.#y * this.#y + this.#z * this.#z); }
    size() { return this.#magnitude(); }
    same(other) { return this.#magnitude === other.#magnitude; }
    static has(o) { return #magnitude in o; }
  }
  class Box {
    #w = 1;
    get #area() { return this.#w * this.#w; }
    constructor(w) { this.#w = w; }
    area() { return this.#area; }
  }
  class Odd {
    #m() { return 1; }
    constructor(flag) { if (flag) return { replaced: true }; }
    check() { return this.#m(); }
    static brand(o) { return #m in o; }
  }
  let sum = 0, same = 0, brands = 0, areas = 0, odd = 0;
  let previous = new Vector(0, 0, 1);
  for (let i = 0; i < 300000; i++) {
    const v = new Vector(i & 7, 1, 2);
    sum += v.size();
    if (v.same(previous)) same++;
    if (Vector.has(v)) brands++;
    previous = v;
    areas += new Box(i & 3).area();
    const o = new Odd((i & 1023) === 0);
    odd += Odd.brand(o) ? o.check() : 100;
  }
  print(sum.toFixed(3), same, brands, areas, odd, Vector.has({}));
})();
