// A throw from an inlined callee inside a `try`, whose unwinding frame must outlive the call.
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
function run() { let t = 0, caught = 0;
for (let i = 0; i < 20000; i++) {
  const p = new A(i, i + 1), q = new B(i & 7, 3);
  t += 0;
  if ((i & 1023) === 0) { try { A.peek(q); } catch (e) { caught += e instanceof TypeError ? 1 : 0; } }
} return t + ':' + caught; }
print("inlined-throw", run());
