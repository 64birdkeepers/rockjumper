// `new C(…)` of a derived class the site cannot name, whose `super()` made the object and whose
// body answers something else.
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
const describe = (o) => {
  if (o === null || typeof o !== "object") { mix(o); return; }
  text(Object.keys(o).join()); for (const k of Object.keys(o)) { const v = o[k]; mix(typeof v === "object" || typeof v === "function" ? 1 : v); }
  text(o.constructor === undefined ? "?" : o.constructor.name);
};
const attempt = (f) => { try { describe(f()); } catch (e) { text(e.constructor.name); text(e.message.length); } };

class A0 { constructor(x) { this.a0 = x; } }
class D1 extends A0 { constructor(x) { super(x); this.d1 = x + 1; } }
class D2 extends A0 { constructor(x) { super(x); return { replaced: x }; } }
class D3 extends A0 { constructor(x) { super(x); return undefined; } }
class D4 extends A0 { constructor(x) { super(x); return 5; } }
class D5 extends A0 { constructor(x) { this.q = 1; super(x); } }
class D6 extends A0 { constructor(x) { } }
class D7 extends A0 { constructor(x) { super(x); super(x); } }
class D8 extends A0 { #p = 1; #m() { return 2; } constructor(x) { super(x); this.r = this.#p + this.#m(); } }
class D9 extends A0 { f = 3; static s = 1; constructor(x) { super(x); this.g = this.f; } }
class D10 extends D1 { constructor(x) { super(x); this.d10 = new.target.name; } }
class D11 extends Array { constructor(...a) { super(...a); this.tag = "arr"; } }
class D12 extends Map { constructor(it) { super(it); this.tag = "map"; } }
class D13 extends Error { constructor(m) { super(m); this.tag = "err"; } }
class D14 extends Promise { constructor(f) { super(f); this.tag = "p"; } }
class D15 extends A0 { constructor(x) { throw new RangeError("boom" + x); } }
class D16 extends A0 { constructor(x, y, z) { super(x); this.y = y; this.z = z; } }
class D17 extends A0 { constructor() { super(...arguments); this.n = arguments.length; } }
class D18 extends A0 { constructor(x) { super(x); this.self = new.target === D18; } }
class D19 extends A0 { constructor(x) { const f = () => super(x); f(); this.arrow = 1; } }
class D20 extends A0 { constructor(x) { try { super(x); } finally { this.fin = 1; } } }
class D21 extends D2 { constructor(x) { super(x); } }
class D22 extends A0 { constructor(x) { super(x); return this; } }
class D23 extends A0 { constructor(x) { return x & 1 ? { odd: x } : super(x); } }
class Nul extends null { constructor() { super(); } }
class Rec extends A0 { constructor(n) { super(n); this.child = n > 0 ? new Rec(n - 1) : null; } }
class Deep extends A0 { constructor(n) { super(n); if (n > 0) new Deep(n - 1); } }
class Seen extends A0 { constructor(x) { super(x); mix(Object.getPrototypeOf(this) === new.target.prototype); } }

const classes = [D1, D2, D3, D4, D5, D6, D7, D8, D9, D10, D11, D12, D13, D14, D15, D16, D17, D18, D19, D20, D21, D22, D23, Nul, Seen];
const args = (C, i) => C === D11 ? [i & 3] : C === D12 ? [[[i, 1]]] : C === D13 ? ["m" + i] : C === D14 ? [(res) => res(i)] : [i, i + 1, i + 2];

// Every class from a site that rotates through all of them, and from one that sees a single class.
function make(C, a) { return new C(...a); }
function make3(C, i) { return new C(i, i + 1, i + 2); }
function one(C, i) { return new C(i); }
for (let round = 0; round < 400; round++) {
  for (let k = 0; k < classes.length; k++) {
    const C = classes[k], i = round * 31 + k;
    attempt(() => make(C, args(C, i)));
    attempt(() => make3(C, i));
    attempt(() => one(C, i));
  }
}
for (let i = 0; i < 4000; i++) attempt(() => one(D1, i));
for (let i = 0; i < 4000; i++) attempt(() => make3(D16, i));

// A class that constructs itself, deeply, and one whose depth is more than the stack has.
attempt(() => one(Rec, 40));
attempt(() => one(Deep, 200));
attempt(() => one(Rec, 1e6));
attempt(() => one(Deep, 1e6));

// The chain changes after the code was made, a parent replaced, a prototype property added, a
// layout changed.
class Other { constructor(x) { this.fromOther = x; } }
const before = classes.map((C) => { try { return Object.keys(one(C, 3)).join(); } catch (e) { return e.constructor.name; } });
text(before.join("|"));
Object.setPrototypeOf(D1, Other);
for (let i = 0; i < 600; i++) attempt(() => one(D1, i));
attempt(() => one(D10, 5));
Object.setPrototypeOf(D1, A0);
A0.prototype.late = 9;
D1.marker = 4;
for (let i = 0; i < 600; i++) attempt(() => one(classes[i % classes.length], i));
Object.defineProperty(D16, "prototype", { value: D16.prototype, writable: false });
for (let i = 0; i < 300; i++) attempt(() => make3(D16, i));
mix(Reflect.construct(D1, [1], D16) instanceof D16);
mix(Reflect.construct(D16, [1], D1) instanceof D1);

// Many objects while the collector runs, some kept.
const kept = [];
for (let i = 0; i < 20000; i++) {
  const o = one(classes[i % 3 === 0 ? 0 : i % 3 === 1 ? 8 : 17], i);
  if (i % 97 === 0) kept.push(o);
}
for (const o of kept) describe(o);

print(t);
