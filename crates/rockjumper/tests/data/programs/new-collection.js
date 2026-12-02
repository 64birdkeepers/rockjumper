// `new Set()` and `new Map()` of the realm's constructors made by the engine's leaf, the same in
// every mode.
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
const state = (c) => {
  mix(c.size); mix(c instanceof Set); mix(c instanceof Map); text(Object.prototype.toString.call(c)); text(Object.keys(c).join());
  text(c.constructor.name); mix(Object.getPrototypeOf(c) === c.constructor.prototype);
};

// Hot, made, filled, read, and left for the collector.
function fresh() { return new Set(); }
function freshMap() { return new Map(); }
let kept = [];
for (let i = 0; i < 20000; i++) {
  const s = fresh(), m = freshMap();
  s.add(i); s.add(i + 1); m.set(i, s); m.set("k", i);
  mix(s.size + m.size); mix(m.get(i) === s); mix(s.has(i + 1));
  if (i % 1999 === 0) { kept.push(s, m); state(s); state(m); }
}
for (let i = 0; i < kept.length; i++) { const c = kept[i]; mix(c.size); for (const v of c) mix(v instanceof Set ? 1 : v); }
{ const s = fresh(); mix(s.size); mix(s.add(1) === s); s.delete(1); mix(s.size); s.add(2); s.clear(); mix(s.size); mix([...fresh().add(3).add(4)].join()); }

// The sets are their own, one made in a loop is not the one before it.
function pair() { const a = new Set(), b = new Set(); a.add(1); return [a, b, a === b]; }
for (let i = 0; i < 3000; i++) { const [a, b, same] = pair(); mix(same); mix(a.size); mix(b.size); }
function viaLoop(n) { const out = []; for (let i = 0; i < n; i++) { const s = new Set(); s.add(i); out.push(s); } return out; }
for (let k = 0; k < 200; k++) { const sets = viaLoop(20); mix(sets.every((s, i) => s.size === 1 && s.has(i))); mix(new Set(sets).size); }

// The same site meets something else, hot, and goes back.
class MySet extends Set { constructor() { super(); this.extra = 1; } }
class Plain extends Set {}
const makers = [Set, Set, Set, MySet, Set, Plain, Set];
function make(C) { return new C(); }
for (let i = 0; i < 12000; i++) { const c = make(makers[i % makers.length]); mix(c.size); mix("extra" in c); if (i < 14) state(c); }
for (let i = 0; i < 4000; i++) mix(make(Map) instanceof Map);
function makeMap(C) { return new C(); }
for (let i = 0; i < 6000; i++) mix(makeMap(i % 100 === 99 ? class extends Map { constructor() { super(); this.tag = i; } } : Map).size);

// A new site that sees one constructor and then another that is not the realm's.
const Original = Set;
function g() { return new Set(); }
for (let i = 0; i < 6000; i++) mix(g().size);
globalThis.Set = class Replaced { constructor() { this.size = 77; } };
for (let i = 0; i < 3000; i++) mix(g().size);
globalThis.Set = Original;
for (let i = 0; i < 3000; i++) mix(g().size);

// The constructor changes under compiled code, a property added (its layout), `Set.prototype`'s own
// prototype, a method replaced.
function h() { return new Map(); }
for (let i = 0; i < 6000; i++) mix(h().size);
Map.marker = 5;
for (let i = 0; i < 3000; i++) { const m = h(); mix(m.size); m.set(1, 2); mix(m.get(1)); }
const MapPrototype = Object.getPrototypeOf(h());
const realSet = MapPrototype.set;
MapPrototype.set = function (k, v) { return realSet.call(this, k, v + 1); };
for (let i = 0; i < 3000; i++) { const m = h(); m.set(1, 2); mix(m.get(1)); }
MapPrototype.set = realSet;
const protoOfSet = Object.getPrototypeOf(Set.prototype);
Object.setPrototypeOf(Set.prototype, Map.prototype);
for (let i = 0; i < 2000; i++) { const s = g(); mix(s instanceof Map); mix(typeof s.get); }
Object.setPrototypeOf(Set.prototype, protoOfSet);
Set.prototype.late = 6;
for (let i = 0; i < 2000; i++) mix(g().late);
const sizeOfSet = Object.getOwnPropertyDescriptor(Set.prototype, "size");
Object.defineProperty(Set.prototype, "size", { get() { return 42; }, configurable: true });
for (let i = 0; i < 1000; i++) mix(g().size);
Object.defineProperty(Set.prototype, "size", sizeOfSet);
for (let i = 0; i < 1000; i++) mix(g().size);

// With arguments, and `new.target` that is not the constructor.
function withArgs(a) { return new Set(a); }
for (let i = 0; i < 3000; i++) mix(withArgs([1, 2, 3]).size);
for (let i = 0; i < 3000; i++) mix(withArgs(undefined).size);
attempt(() => withArgs(5));
mix(withArgs(null).size);
mix(withArgs("abc").size);
mix(withArgs(new Map([[1, 2]])).size);
function reflected(T) { return Reflect.construct(Set, [], T); }
for (let i = 0; i < 2000; i++) { const s = reflected(MySet); mix(s instanceof MySet); mix(s.size); mix("extra" in s); }
attempt(() => Set());
attempt(() => Map.call({}));
attempt(() => new (Set.bind(null))().size);

// Many while the collector runs, kept and not.
const sets = [];
for (let i = 0; i < 60000; i++) { const s = new Set(); if (i % 5 === 0) s.add(i); if (i % 29 === 0) sets.push(s); }
for (const s of sets) mix(s.size);

print(t);
