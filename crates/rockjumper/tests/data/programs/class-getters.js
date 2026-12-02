// Class accessors called through the shared call stub, other layouts, throwing, replaced and
// inherited getters.
class Point {
  constructor(x, y) { this._x = x; this._y = y; }
  get x() { return this._x; }
  get y() { return this._y; }
  get sum() { return this.x + this.y; }
  set x(v) { this._x = v; }
}
class Shifted extends Point { get x() { return this._x + 1000; } }
const plain = { _v: 7, get v() { return this._v; } };
const thrower = { get boom() { throw new Error("boom"); } };
let total = 0;
const log = [];
const points = [];
for (let i = 0; i < 200; i++) points.push(i % 3 === 0 ? new Shifted(i, i * 2) : new Point(i, i * 2));
// The hot shape, two layouts through one site, and an accessor that reads another accessor.
for (let r = 0; r < 2000; r++) {
  for (const p of points) total = (total + p.x + p.y + p.sum) | 0;
  total = (total + plain.v) | 0;
}
// The setter beside the getter, and the receiver each is given.
const one = new Point(1, 2);
one.x = 40;
log.push(one.x, one._x, one.sum);
// A getter that throws, caught, and the site still right afterwards.
try { total += thrower.boom; } catch (e) { log.push(e.message); }
log.push(one.x);
// Replaced after the site has learned it, the guard has to notice.
Object.defineProperty(Point.prototype, "y", { get() { return -1; }, configurable: true });
let after = 0;
for (let r = 0; r < 500; r++) for (const p of points) after = (after + p.y) | 0;
log.push(after);
// A getter on an object with no prototype of its own, reached through `Reflect.get`.
log.push(Reflect.get(plain, "v"), Object.getOwnPropertyDescriptor(Point.prototype, "x").get.call(one));
print("class-getters " + total + " " + log.join(","));
