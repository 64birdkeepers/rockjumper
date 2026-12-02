// Array iterators made by `values`, `keys`, `entries` and `[Symbol.iterator]` of every receiver,
// the later ones under the first's layout.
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
const drain = (it) => { let n = 0; for (let r = it.next(); !r.done && n < 50; r = it.next()) { mix(r.value); n++; } return n; };
const shape = (it) => {
  const proto = Object.getPrototypeOf(it);
  mix(proto === Object.getPrototypeOf([][Symbol.iterator]()));
  mix(Reflect.ownKeys(it).length);
  mix(Object.isExtensible(it));
  text(Object.prototype.toString.call(it));
  mix(it[Symbol.iterator]() === it);
};

const Values = Array.prototype.values, Keys = Array.prototype.keys, Entries = Array.prototype.entries;
const packed = [1, 2, 3, 4], holey = [1, , 3, , 5], sparse = []; sparse[40] = "x"; sparse[3] = "y";
const doubles = [1.5, 2.5, 3.5], mixed = [1, "a", {}, null, undefined, 2.5];
const frozen = Object.freeze([7, 8, 9]);
class Sub extends Array {}
const sub = Sub.from([5, 6, 7]);
const like = { length: 3, 0: "a", 1: "b", 2: "c" };
const bigLength = { length: 2 ** 40, 0: "first" };
const receivers = [packed, holey, sparse, doubles, mixed, frozen, sub, like, "str", 5, true, Symbol.iterator.description, new Uint8Array([1, 2, 3]), new Set([1, 2]).keys, function () { return arguments; }(4, 5, 6)];

// Made hot, of every receiver and by every method.
for (let i = 0; i < 6000; i++) {
  const r = receivers[i % receivers.length];
  const kind = i % 4;
  attempt(() => {
    const it = kind === 0 ? Values.call(r) : kind === 1 ? Keys.call(r) : kind === 2 ? Entries.call(r) : Array.prototype[Symbol.iterator].call(r);
    if (i < 80) { shape(it); mix(drain(it)); }
    return it;
  });
}
for (let i = 0; i < 6000; i++) {
  const it = packed[Symbol.iterator](), jt = doubles.values(), kt = holey.keys(), lt = mixed.entries();
  if (i < 6) { mix(drain(it)); mix(drain(jt)); mix(drain(kt)); mix(drain(lt)); } else { mix(it.next().value); mix(jt.next().value); mix(kt.next().value); mix(lt.next().value[1]); }
}
attempt(() => Values.call(null));
attempt(() => Values.call(undefined));
attempt(() => { const it = Values.call(bigLength); return it.next().value; });
attempt(() => { const it = Values.call(new Proxy([1, 2], { get(target, key) { if (key === "length") throw new RangeError("length"); return target[key]; } })); return drain(it); });
attempt(() => { const it = Values.call(new Proxy([1, 2, 3], {})); return drain(it); });

// An iterator keeps its array, growing and shrinking it while it is walked, and finishing.
for (let i = 0; i < 2000; i++) {
  const a = [1, 2, 3];
  const it = a.values();
  mix(it.next().value); a.push(4); mix(it.next().value); a.length = 2; mix(it.next().done); a.push(9); mix(it.next().done);
  const done = [].values(); done.next(); [].push.call(done, 1); mix(done.next().done);
}

// Objects made around them while the collector runs, the iterators are kept, their arrays are not.
const kept = [];
for (let i = 0; i < 40000; i++) {
  const it = [i, i + 1, i + 2].values();
  if (i % 211 === 0) kept.push(it);
  if (i % 5000 === 0) mix(it.next().value);
}
for (const it of kept) { mix(it.next().value); mix(it.next().value); mix(it.next().value); mix(it.next().done); }

// The iterator's prototype changes, before one is made, and after.
const IteratorPrototype = Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]()));
const ArrayIteratorPrototype = Object.getPrototypeOf([][Symbol.iterator]());
const early = packed.values();
const realNext = ArrayIteratorPrototype.next;
ArrayIteratorPrototype.next = function () { const r = realNext.call(this); if (!r.done) r.value = "<" + r.value + ">"; return r; };
mix(drain(early)); mix(drain(packed.values())); mix(drain(packed.entries().constructor === Object ? [].values() : packed.keys()));
for (let i = 0; i < 3000; i++) mix(doubles.values().next().value);
ArrayIteratorPrototype.next = realNext;
mix(drain(packed.values()));
IteratorPrototype.marker = 3;
mix(packed.values().marker);
Object.setPrototypeOf(ArrayIteratorPrototype, null);
attempt(() => packed.values().next().value);
attempt(() => { const it = packed.values(); return typeof it[Symbol.iterator]; });
Object.setPrototypeOf(ArrayIteratorPrototype, IteratorPrototype);
for (let i = 0; i < 2000; i++) mix(packed.values().next().value);
shape(packed.values());

print(t);
