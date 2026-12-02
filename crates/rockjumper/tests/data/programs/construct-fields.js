// Class construction in compiled code, each field written once into the final layout, and what must
// still be asked.
let t = 0;
const mix = (v) => {
  if (typeof v === "number") { t = (t * 31 + ((v * 1000) | 0)) | 0; return; }
  const s = String(v);
  for (let i = 0; i < s.length; i++) t = (t * 31 + s.charCodeAt(i)) | 0;
};

// The ray tracer's vector, public fields of 0, assigned by the constructor, read back.
class Vec { x = 0; y = 0; z = 0; constructor(x, y, z) { this.x = x; this.y = y; this.z = z; } }
function sub(a, b) { return new Vec(a.x - b.x, a.y - b.y, a.z - b.z); }
function dot(a, b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
let acc = new Vec(1, 2, 3);
for (let i = 0; i < 30000; i++) {
  const d = sub(new Vec(i, i * 0.5, 1), acc);
  acc = new Vec(d.x * 0.001, d.y * 0.001 + 1, dot(d, d) * 1e-9);
  if ((i & 4095) === 0) mix(acc.x + acc.y + acc.z);
}
mix(acc.x); mix(acc.y); mix(acc.z);

// A field initialiser with a side effect, and a constructor that reads the field first.
let counter = 0;
class Tagged { id = ++counter; sum = 0; constructor(n) { this.sum = this.id + n; this.n = n; } }
let tags = 0;
for (let i = 0; i < 20000; i++) { const o = new Tagged(i & 7); tags += o.sum + o.n + o.id; }
mix(tags); mix(counter);

// `this` handed on in the middle of a constructor, what is read later is what was written.
const seen = [];
class Leaky { a = 1; constructor(v) { this.a = v; seen.push(this); this.b = v * 2; this.c = this.a + this.b; } }
let leaked = 0;
for (let i = 0; i < 6000; i++) {
  const o = new Leaky(i);
  leaked += o.c;
  if (seen.length > 50) { for (const s of seen) leaked += s.a + s.b + s.c; seen.length = 0; }
}
mix(leaked);

// A constructor that throws half way, the object is lost, the next is whole.
class Fragile { p = 0; q = 0; constructor(v) { this.p = v; if (v % 7 === 3) throw new RangeError("v" + v); this.q = v + 1; } }
let thrown = 0, built = 0;
for (let i = 0; i < 20000; i++) {
  try { const f = new Fragile(i); built += f.p + f.q; } catch (e) { thrown += e instanceof RangeError ? 1 : 0; }
}
mix(thrown); mix(built);

// A derived class whose fields arrive as super() returns, and one that reads `this` after.
class Base { u = 1; constructor(v) { this.v = v; } }
class Derived extends Base { w = 2; constructor(v) { super(v); this.w += this.u + this.v; } }
class Leaf extends Derived { k = 7; }
let kinds = 0;
for (let i = 0; i < 10000; i++) { const d = new Derived(i & 31), l = new Leaf(i & 3); kinds += d.w + d.u + l.k + l.w + l.v; }
mix(kinds);

// A class made afresh each time, the callee is not a constant, and the initialisers differ.
const made = [];
function mk(n) { return class { v = n; constructor(a) { this.a = a; } }; }
for (let i = 0; i < 5; i++) made.push(mk(i * 10));
let classes = 0;
for (let r = 0; r < 4000; r++) { const C = made[r % 5]; const o = new C(r); classes += o.v + o.a; }
mix(classes);

// `new.target` another class, the prototype is the one the construct names.
class Shape2 { n = 0; constructor() { this.n = 2; } }
class Other { tag() { return "other"; } }
let protos = 0;
for (let i = 0; i < 3000; i++) {
  const o = Reflect.construct(Shape2, [], Other);
  protos += (Object.getPrototypeOf(o) === Other.prototype ? 1 : 0) + o.n + (o instanceof Shape2 ? 1000 : 0);
  protos += new Shape2().n;
}
mix(protos);

// A function whose `prototype` is assigned between constructs, not a class, still checked.
function Old(x) { this.x = x; this.y = 2; }
const P1 = { which() { return 1; } }, P2 = { which() { return 2; } };
let which = 0;
for (let i = 0; i < 6000; i++) {
  Old.prototype = (i & 512) ? P2 : P1;
  const o = new Old(i);
  which += o.which() + o.x + (Object.getPrototypeOf(o) === Old.prototype ? 5 : 0);
}
mix(which);

// A field that changes type, int, double, string, object.
class Poly { a = 0; b = 0; constructor(a, b) { this.a = a; this.b = b; } }
const argsets = [[1, 2], [1.5, 2.5], ["s", "t"], [{ k: 1 }, null], [3, "mixed"], [undefined, 4], [2 ** 40, -0]];
let polys = 0;
for (let i = 0; i < 14000; i++) { const [a, b] = argsets[(i >> 9) % 7 === 0 ? i % 7 : (i % 3 === 0 ? 0 : 1)]; const o = new Poly(a, b); polys += (typeof o.a).length + (typeof o.b).length; mix(o.a); mix(o.b); }
for (const [a, b] of argsets) { const o = new Poly(a, b); mix(o.a); mix(o.b); }
mix(polys);

// More fields than the record holds.
class Wide {
  f0 = 0; f1 = 1; f2 = 2; f3 = 3; f4 = 4; f5 = 5; f6 = 6; f7 = 7; f8 = 8; f9 = 9; f10 = 10; f11 = 11; f12 = 12;
  constructor(v) { this.f0 = v; this.f12 = v + 12; this.f6 += v; this.extra = v; }
}
let wide = 0;
for (let i = 0; i < 8000; i++) { const w = new Wide(i); wide += w.f0 + w.f1 + w.f6 + w.f11 + w.f12 + w.extra; }
mix(wide);

// A field that is not a setter's, fields define, constructor assignments assign.
const logged = [];
class Shadow { set v(x) { logged.push(x); } v = 1; constructor() { this.v = 2; } }
let shadows = 0;
for (let i = 0; i < 3000; i++) { const s = new Shadow(); shadows += s.v; }
mix(shadows); mix(logged.length);

// A constructor that stops the object growing, and one that freezes it.
class Sealed { a = 1; constructor(grow) { this.a = 2; Object.preventExtensions(this); if (grow) this.late = 3; } }
let sealed = 0;
for (let i = 0; i < 4000; i++) { try { const s = new Sealed(i % 2 === 0); sealed += s.a + (s.late || 0); } catch (e) { sealed += e instanceof TypeError ? 100 : 1000; } }
class Frozen { a = 1; b = 2; constructor() { this.a = 5; Object.freeze(this); } }
for (let i = 0; i < 3000; i++) { const f = new Frozen(); sealed += f.a + f.b + (Object.isFrozen(f) ? 1 : 0); }
mix(sealed);

// A static default shared by every instance, and the class's own statics read in a constructor.
class Cfg { static shared = { n: 0 }; static made = 0; hold = Cfg.shared; id = 0; constructor() { this.id = ++Cfg.made; Cfg.shared.n += 1; } }
let cfgs = 0, first = null;
for (let i = 0; i < 5000; i++) { const c = new Cfg(); if (first === null) first = c; cfgs += c.id + (c.hold === first.hold ? 1 : 0); }
mix(cfgs); mix(Cfg.shared.n);

// Objects made while half made, a collection between the fields.
class Holder { a = null; b = null; c = null; constructor(i) { this.a = [i, i + 1]; this.b = { k: "k" + i }; this.c = "x".repeat(i & 15) + i; } }
const keep = [];
let held = 0;
for (let i = 0; i < 60000; i++) {
  const h = new Holder(i);
  if ((i & 63) === 0) keep.push(h);
  held += h.a[1] + h.b.k.length + h.c.length;
}
for (const h of keep) held += h.a[0] + h.b.k.length;
mix(held);

// What an instance looks like from outside.
const sample = new Tagged(3), pv = new Vec(1.5, 2, 3);
mix(Object.keys(sample).join()); mix(JSON.stringify(pv)); mix(Object.keys(new Poly(1, 2)).join());
mix(JSON.stringify(new Wide(1)));

print(t);
