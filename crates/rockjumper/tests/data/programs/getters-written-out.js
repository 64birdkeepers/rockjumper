// Getters inlined at the property read, over private fields, inherited, throwing, reshaped and on
// another layout.
class Point {
  #x; #y;
  constructor(x, y) { this.#x = x; this.#y = y; }
  get x() { return this.#x; }
  get y() { return this.#y; }
  get sum() { return this.x + this.y; }
  get risky() { if (this.#x % 97 === 13) throw new RangeError("r"); return this.#x; }
}
class Point3 extends Point {
  #z;
  constructor(x, y, z) { super(x, y); this.#z = z; }
  get z() { return this.#z; }
}
const proto = { get twice() { return this.v * 2; } };
function reads(p) { return p.x * 3 + p.y + p.sum; }
function safely(p) { try { return p.risky; } catch (e) { return e instanceof RangeError ? -1 : -2; } }
function twiceOf(o) { return o.twice; }
let checksum = 0;
for (let i = 0; i < 30000; i++) {
  const p = (i & 7) === 7 ? new Point3(i, i + 1, i + 2) : new Point(i, i + 1);
  checksum = (checksum + reads(p) + safely(p)) % 1000000007;
  const o = Object.create(proto); o.v = i;
  checksum = (checksum + twiceOf(o)) % 1000000007;
  if (i === 20000) Object.defineProperty(proto, "twice", { get() { return this.v * 5; } });
  if ((i & 1023) === 0) checksum = (checksum + twiceOf({ twice: 11 })) % 1000000007;
}
print(checksum);
