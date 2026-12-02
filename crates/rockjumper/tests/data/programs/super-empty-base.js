// `super()` ending at a base without a constructor, entered for many subclasses with an unknown
// `new.target`.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else if (typeof v === "symbol") n = 19;
  else if (typeof v === "function") n = 23;
  else if (typeof v === "object") n = 29;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};
const text = (v) => { for (const ch of String(v)) t = (t * 31 + ch.charCodeAt(0)) | 0; };
const attempt = (f) => { try { mix(f()); } catch (e) { text(e.constructor.name); } };
const shape = (o) => { text(Object.keys(o).join()); text(o.constructor.name); mix(o instanceof Expression); };

class Node {}
class Value extends Node { get kind() { return "value"; } }
class Expression extends Value {
  constructor(origin) { super(); this._origin = origin; this._type = null; }
  get origin() { return this._origin; }
}
class Dot extends Expression { constructor(o, base, name) { super(o); this.base = base; this.name = name; } }
class Call extends Expression { constructor(o, f, args) { super(o); this.callee = f; this.args = args; } }
class Index extends Expression { constructor(o, base, at) { super(o); this.base = base; this.at = at; this.extra = 1; } }
class Lit extends Expression { constructor(o, v) { super(o); this.value = v; } }
class Assign extends Expression { constructor(o, l, r) { super(o); this.left = l; this.right = r; this.flag = true; this.more = [l, r]; } }
class Bare extends Expression {}
class Neg extends Expression { constructor(o, e) { super(o); this.e = e; } }
const classes = [Dot, Call, Index, Lit, Assign, Bare, Neg];

// Hot, every subclass through the one `Expression` body, by `new` of a known class and of one read
// at run time.
function make(i) {
  switch (i % 7) {
    case 0: return new Dot(i, null, "x");
    case 1: return new Call(i, null, [i]);
    case 2: return new Index(i, null, i);
    case 3: return new Lit(i, i * 2);
    case 4: return new Assign(i, 1, 2);
    case 5: return new Bare(i);
    default: return new Neg(i, i);
  }
}
function viaConstructor(proto, i) { return new proto.constructor(i, i, i); }
function viaIndex(i) { const C = classes[i % 7]; return new C(i, i, i); }
let objects = [];
for (let i = 0; i < 4000; i++) {
  const a = make(i), b = viaIndex(i), c = viaConstructor(a, i);
  mix(a._origin); mix(b._origin); mix(c._origin);
  if (i < 14) { shape(a); shape(b); shape(c); }
  if (i % 500 === 0) objects.push(a, b, c);
}
for (const o of objects) { shape(o); mix(Object.getPrototypeOf(o) === o.constructor.prototype); mix(o.origin); }

// A `new.target` that is not one of the classes.
function Plain() {}
Plain.prototype = { marker: 1 };
const asTarget = (target, i) => Reflect.construct(Expression, [i], target);
for (let i = 0; i < 200; i++) {
  const o = asTarget(Plain, i);
  mix(Object.getPrototypeOf(o) === Plain.prototype); mix(o.marker); mix(o instanceof Expression); mix(o._origin);
  const p = asTarget(Dot, i); mix(p instanceof Dot); mix(p.name); mix(Object.keys(p).join().length);
}
const noProto = function () {}; noProto.prototype = null;
attempt(() => { const o = asTarget(noProto, 1); mix(Object.getPrototypeOf(o) === Object.prototype); return o._origin; });
const numProto = function () {}; numProto.prototype = 5;
attempt(() => { const o = asTarget(numProto, 2); mix(Object.getPrototypeOf(o) === Object.prototype); return o._origin; });
let reads = 0;
const getterTarget = new Proxy(function () {}, { get(target, key) { if (key === "prototype") { reads++; return { got: reads }; } return target[key]; } });
for (let i = 0; i < 20; i++) attempt(() => { const o = asTarget(getterTarget, i); return o.got; });
mix(reads);
const throwing = new Proxy(function () {}, { get(target, key) { if (key === "prototype") throw new RangeError("prototype"); return target[key]; } });
attempt(() => asTarget(throwing, 3));
attempt(() => Reflect.construct(Expression, [1], () => {}));       // an arrow is no constructor
attempt(() => Reflect.construct(Expression, [1], Math.max));
attempt(() => Reflect.construct(Expression, [1], new Proxy(Dot, {})));
attempt(() => { const o = Reflect.construct(Expression, [1], new Proxy(Plain, { get(t, k) { return k === "prototype" ? { viaProxy: 1 } : t[k]; } })); return o.viaProxy; });
attempt(() => Expression(1));                                      // a class called without `new`

// A class with fields between the shared constructor and the base, its own fields are made after
// `super()` answers.
class WithFields extends Expression { f = 5; g = [this._origin]; constructor(o) { super(o); this.after = this.f + 1; } }
class FieldsOnly extends Expression { h = "h"; }
for (let i = 0; i < 400; i++) {
  const w = new WithFields(i), x = new FieldsOnly(i);
  mix(w.f); mix(w.g[0]); mix(w.after); mix(x.h); mix(x._origin);
  if (i < 3) { shape(w); shape(x); }
}

// The chain changes after the code was made, the intermediate class's prototype, the base's, a
// constructor's layout.
class Other { constructor() { this.fromOther = 1; } }
function churn(n) { let c = 0; for (let i = 0; i < n; i++) { const o = make(i); c += o._origin & 3; if ("fromOther" in o) c += 1000; } return c; }
mix(churn(3000));
Object.setPrototypeOf(Value, Other);  // now reaching `Other`'s constructor
mix(churn(2000));
const dot = new Dot(1, 2, 3);
mix(dot.fromOther);
Object.setPrototypeOf(Value, Node);
mix(churn(2000));
Value.marker = 1;  // its own layout moves
mix(churn(2000));
Node.prototype.late = 7;
mix(new Dot(1, 2, 3).late);
Object.defineProperty(Expression, "prototype", { value: Expression.prototype, writable: false });
mix(churn(1000));

// Many objects while the collector runs.
const keep = [];
for (let i = 0; i < 30000; i++) { const o = make(i); if (i % 97 === 0) keep.push(o); }
for (const o of keep) { mix(o._origin); text(o.constructor.name); }

print(t);
