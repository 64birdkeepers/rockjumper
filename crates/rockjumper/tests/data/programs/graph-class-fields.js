// Class fields in compiled code, public, private, a body evaluated twice, subclass fields after
// `super()`, missing members and statics.
function make(tag) {
  return class Point {
    #x = 0; #y = 0; label = tag; static count = 0;
    constructor(x, y) { this.#x = x; this.#y = y; Point.count++; }
    get x() { return this.#x; }
    sum(other) { return this.#x + other.#y + this.label.length; }
    move(d) { this.#x += d; this.#y -= d; return this; }
    static peek(o) { return o.#x; }
  };
}
const A = make("a"), B = make("bee");
class C extends A { #z = 5; w = 1; constructor(x) { super(x, x * 2); this.w += this.#z; } z() { return this.#z + this.w; } }
let t = 0, caught = 0;
for (let i = 0; i < 20000; i++) {
  const p = new A(i, i + 1), q = new B(i & 7, 3), c = new C(i & 15);
  t += p.sum(p) + q.sum(q) + p.move(2).x + c.z() + c.sum(p) + A.peek(c);
  if ((i & 1023) === 0) { try { A.peek(q); } catch (e) { caught += e instanceof TypeError ? 1 : 0; } }
}
print(t, caught, A.count, B.count);
