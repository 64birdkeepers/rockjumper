// Inherited setters at store sites, receivers, throws, replacements, deeper chains and class
// setters.
const out = [];
function log(x) { out.push(String(x)); }
function Features() { this._ref = 0; this._inc = 0; }
Features.prototype.__defineSetter__("ref", function (v) { this._ref = v | 0; this._key = (this._key & ~0xff) | (v & 0xff); });
Features.prototype.__defineGetter__("ref", function () { return this._ref; });
Features.prototype.__defineSetter__("inc", function (v) { this._inc = v; if (v < 0) throw new RangeError("inc " + v); });
Features.prototype._key = 0;
class Id { constructor() { this.f = new Features(); } set key(v) { this._k = v; this.f.ref = v & 0xff; this.f.inc = v >> 8; } get key() { return this._k; } }
class Sub extends Id { set key(v) { super.key = v * 2; this.sub = true; } }
function Deep() {}
Deep.prototype = Object.create(Features.prototype);
let sum = 0, thrown = 0;
function round(i) {
  const a = new Id(), b = new Sub(), d = new Deep();
  for (let j = 0; j < 50; j++) {
    a.key = i * 50 + j;            // setter through the class
    b.key = j;                     // the subclass's, which calls super's
    d.ref = j + i;                 // a setter two hops up
    sum += a.f._ref + a.f._key + b.f._ref + d._ref + d._key;
    try { a.f.inc = (j & 7) === 7 ? -1 : j; } catch (e) { thrown++; }
  }
  // the same site with objects of two layouts, one of them with an own `ref` that shadows
  const own = new Features(); Object.defineProperty(own, "ref", { value: 5, writable: true, configurable: true });
  for (let j = 0; j < 20; j++) { const t = j & 1 ? own : d; t.ref = j; sum += t._ref + (own.ref | 0); }
  return sum;
}
for (let i = 0; i < 60; i++) round(i);
log("sum " + sum + " thrown " + thrown);
// the setter is replaced on the prototype, the generation moves, the site relearns
Features.prototype.__defineSetter__("ref", function (v) { this._ref = -v; });
for (let i = 0; i < 30; i++) round(i);
log("replaced " + sum);
// then by a data property on the prototype, the store now adds an own property
delete Features.prototype.ref; Features.prototype.ref = 1;
for (let i = 0; i < 30; i++) round(i);
const probe = new Deep(); probe.ref = 9;
log("data " + sum + " " + probe.hasOwnProperty("ref") + " " + probe.ref + " " + probe._ref);
print(out.join("\n"));
