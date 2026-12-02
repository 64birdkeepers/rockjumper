// A class constructor called without `new` is a `TypeError` whatever has run before, in every mode.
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
const outcome = (f) => { try { const r = f(); mix(r); text("returned"); return false; } catch (e) { text(e.constructor.name); text(e.message); return true; } };

class Empty {}
class Base { constructor(x) { this.x = x; } }
class Derived extends Base { constructor(x) { super(x); this.y = 1; } }
class OverEmpty extends Empty { constructor(x) { super(); this.z = x; } }
class Chain extends Derived {}
class Defaulted extends Empty {}
class WithFields extends Base { f = 3; constructor(x) { super(x); this.g = this.f; } }
class Returns extends Base { constructor(x) { super(x); return { replaced: x }; } }
const classes = { Empty, Base, Derived, OverEmpty, Chain, Defaulted, WithFields, Returns };

// Constructed until their bodies are compiled, in every shape, by name, through a variable, through
// `super()`.
for (let i = 0; i < 4000; i++) {
  mix(new Empty().constructor === Empty); mix(new Base(i).x); mix(new Derived(i).y); mix(new OverEmpty(i).z); mix(new Chain(i).y);
  mix(new Defaulted() instanceof Empty); mix(new WithFields(i).g); mix(new Returns(i).replaced);
  const C = Object.values(classes)[i & 7]; mix(new C(i) instanceof Object);
}

// Then called, directly, through a variable, `.call`, `.apply`, `Reflect.apply`, a bound function,
// a callback, a getter.
const direct = { Empty: () => Empty(), Base: () => Base(1), Derived: () => Derived(2), OverEmpty: () => OverEmpty(3), Chain: () => Chain(4),
  Defaulted: () => Defaulted(), WithFields: () => WithFields(5), Returns: () => Returns(6) };
for (const [name, f] of Object.entries(direct)) {
  let threw = 0;
  for (let i = 0; i < 3000; i++) if (outcome(f)) threw++;
  mix(threw); text(name);
}
for (const C of Object.values(classes)) {
  let threw = 0;
  for (let i = 0; i < 2000; i++) {
    if (outcome(() => C(i))) threw++;
    if (outcome(() => C.call(null, i))) threw++;
    if (outcome(() => C.apply(undefined, [i]))) threw++;
    if (outcome(() => Reflect.apply(C, {}, [i]))) threw++;
    if (outcome(() => C.bind(null, i)())) threw++;
    if (outcome(() => [i].map(C))) threw++;
    if (outcome(() => ({ get v() { return C(i); } }).v)) threw++;
  }
  mix(threw);
}
// Constructed again afterwards, which still works, and by `Reflect.construct` with another
// `new.target`.
for (let i = 0; i < 500; i++) {
  mix(new Derived(i).x); mix(Reflect.construct(Derived, [i], Chain) instanceof Chain); mix(new Chain(i).y); mix(new OverEmpty(i).z);
}
mix(Reflect.construct(Base, [9], Derived).x);
print(t);
