// Class fields initialised in the chain, public, private, computed and static, reading `this` and
// earlier fields, in base and derived classes.
var out = [];
var counter = 0;
var key = 'computed';
class Point {
  x = 1;
  y = this.x + 1;
  [key] = 'k';
  #secret = 40;
  seen = new.target;
  bound = () => this.x;
  #twice() { return this.#secret * 2; }
  viaPrivate = this.#twice();
  id = ++counter;
  static made = 'static';
  peek() { return this.#secret; }
}
class Point3 extends Point {
  z = this.y + 1;
  constructor(scale) { super(); this.scale = scale; }
}
class Plain extends Point3 {}
var sum = 0;
for (var i = 0; i < 4000; i++) {
  var p = i % 3 === 0 ? new Point() : i % 3 === 1 ? new Point3(i) : new Plain(2);
  sum += p.x + p.y + p.viaPrivate + p.bound() + (p.z | 0) + p.peek();
}
out.push(sum, counter);
var q = new Point3(5);
out.push([q.x, q.y, q.z, q.computed, String(q.seen), q.bound(), q.viaPrivate, q.scale, Point.made, Object.keys(q).join('/')].join(','));
class Throws { a = 1; b = (() => { throw new RangeError('field'); })(); }
try { new Throws(); out.push('no error'); } catch (e) { out.push('caught ' + e.name); }
class Elsewhere { constructor() { return { from: 'elsewhere' }; } }
class Stamped extends Elsewhere { stamp = 'stamped'; #mark = 1; static has(o) { return #mark in o; } }
var stamped = new Stamped();
out.push(stamped.from + ':' + stamped.stamp + ':' + Stamped.has(stamped) + ':' + (stamped instanceof Stamped));
var fieldsInChainResult = out.join(' ');
