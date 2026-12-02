// An object past the shared bound with a delete becomes a dictionary.
function big(proto) {
  const o = proto === undefined ? {} : Object.create(proto);
  for (let i = 0; i < 1100; i++) o["p" + i] = i;
  delete o.p5;
  return o;
}
const out = [];
const show = (label, value) => out.push(label + ": " + value);
const tail = (o, n = 6) => Object.keys(o).slice(-n).join();

// Order through deletes and re-adds, symbols and indices beside names.
{
  const o = big();
  const s1 = Symbol("s1"), s2 = Symbol("s2");
  o.a = 1; o[s1] = 2; o.b = 3; o[7] = "seven"; o["3"] = "three";
  delete o.a; o.c = 4; o.a = 5; o[s2] = 6; delete o[s1]; o[s1] = 7;
  show("keys", Object.keys(o).slice(0, 3).join() + "..." + tail(o));
  show("names", Object.getOwnPropertyNames(o).filter((k) => k.length < 3).join());
  show("symbols", Object.getOwnPropertySymbols(o).map(String).join());
  show("ownKeys", Reflect.ownKeys(o).filter((k) => typeof k === "symbol" || k.length < 3).map(String).join());
  show("values", [o.a, o.b, o.c, o[s1], o[s2], o[7], o[3], o.p4, o.p5, o.p6].join());
}

// Attributes.
{
  const o = big();
  Object.defineProperty(o, "ro", { value: 1, writable: false, enumerable: true, configurable: false });
  o.ro = 2;
  let strict;
  try { (function () { "use strict"; o.ro = 3; })(); strict = "no throw"; } catch (e) { strict = e.constructor.name; }
  show("readonly", o.ro + " " + strict + " " + delete o.ro + " " + o.ro);
  let strictDelete;
  try { (function () { "use strict"; delete o.ro; })(); strictDelete = "no throw"; } catch (e) { strictDelete = e.constructor.name; }
  show("strictDelete", strictDelete);
  Object.defineProperty(o, "hidden", { value: 9, enumerable: false, writable: true, configurable: true });
  show("hidden", Object.keys(o).includes("hidden") + " " + o.hidden + " " + JSON.stringify(Object.getOwnPropertyDescriptor(o, "hidden")));
  Object.defineProperty(o, "hidden", { enumerable: true });
  show("hiddenNow", Object.keys(o).includes("hidden") + " " + tail(o, 2));
}

// Accessors on the object, replaced by data and back.
{
  const o = big();
  let log = [];
  Object.defineProperty(o, "acc", { get() { log.push("get"); return 41; }, set(v) { log.push("set" + v); }, configurable: true, enumerable: true });
  o.acc = 1; const read = o.acc;
  delete o.acc; o.acc = 2;
  Object.defineProperty(o, "acc", { get() { return "g"; }, configurable: true });
  show("accessor", log.join() + " " + read + " " + o.acc + " " + tail(o, 2));
}

// The chain decides, a setter, a read-only property, a getter alone.
{
  let hits = [];
  const proto = {
    set viaSetter(v) { hits.push("setter" + v); },
    get onlyGetter() { return "getter"; },
  };
  Object.defineProperty(proto, "locked", { value: "proto", writable: false });
  const o = big(proto);
  o.viaSetter = 1; o.onlyGetter = 2; o.locked = 3; o.free = 4;
  let strict;
  try { (function () { "use strict"; o.locked = 5; })(); strict = "no throw"; } catch (e) { strict = e.constructor.name; }
  show("chain", hits.join() + " " + Object.hasOwn(o, "viaSetter") + " " + o.onlyGetter + " " + o.locked + " " + o.free + " " + strict);
}

// Integrity and extensibility.
{
  const o = big();
  Object.preventExtensions(o);
  o.added = 1;
  show("preventExtensions", o.added + " " + Object.isExtensible(o) + " " + delete o.p1 + " " + o.p1);
  const f = big();
  Object.freeze(f);
  f.p2 = "x"; f.added = 1;
  show("frozen", f.p2 + " " + f.added + " " + Object.isFrozen(f) + " " + delete f.p3);
  const s = big();
  Object.seal(s);
  s.p2 = "y"; s.added = 1;
  show("sealed", s.p2 + " " + s.added + " " + Object.isSealed(s) + " " + delete s.p3);
}

// A dictionary made a prototype, read through objects that inherit from it.
{
  const d = big();
  d.shared = "first";
  const children = [Object.create(d), Object.create(d)];
  function readShared(c) { return c.shared + c.p7; }
  let reads = [];
  for (let r = 0; r < 300; r++) reads.push(readShared(children[r & 1]));
  d.shared = "second"; delete d.p7; d.p7 = 77;
  reads.push(readShared(children[0]));
  Object.setPrototypeOf(d, { inherited: "from new proto" });
  show("asPrototype", reads[0] + " " + reads[reads.length - 1] + " " + children[1].inherited);
}

// for-in while deleting and adding.
{
  const o = big();
  const seen = [];
  let first = true;
  for (const k in o) {
    if (first) { for (let i = 10; i < 1090; i++) delete o["p" + i]; o.lateAdded = 1; first = false; }
    seen.push(k);
  }
  show("forIn", seen.length + " " + seen.slice(0, 4).join() + " " + seen.includes("p20") + " " + seen.slice(-2).join());
}

// Copies of a dictionary and into one.
{
  const o = big();
  o.z = { deep: 1 };
  const spread = { ...o };
  const assigned = Object.assign(big(), { extra: 1, p0: "over" });
  show("copies", Object.keys(spread).length + " " + spread.z.deep + " " + JSON.stringify(spread).length + " " + assigned.p0 + " " + assigned.extra + " " + tail(assigned, 2));
  show("entries", Object.entries(o).slice(-2).join("|") + " " + Object.values(o).length);
  show("json", JSON.stringify(o).slice(0, 30) + " " + JSON.stringify(o).slice(-20));
  show("in", ("p0" in o) + " " + ("p5" in o) + " " + o.hasOwnProperty("p1099") + " " + ("toString" in o));
}

// Compiled code writing and reading through named and keyed sites, then deleting.
{
  const o = big();
  function write(obj, k, v) { obj[k] = v; obj.named = v; return obj[k] + obj.named; }
  function erase(obj, k) { delete obj[k]; return k in obj; }
  let sum = 0;
  for (let r = 0; r < 5000; r++) { sum += write(o, "k" + (r % 97), r); if (r % 3 === 0) erase(o, "k" + ((r + 50) % 97)); }
  show("compiled", sum + " " + Object.keys(o).length + " " + tail(o, 3));
}

// Under pressure, the keys a dictionary takes survive collections they meet young.
{
  const o = big();
  for (let r = 0; r < 20000; r++) {
    const key = "young" + r;
    o[key] = r;
    if (r % 2) delete o["young" + (r - 1)];
    if (r % 997 === 0 && typeof gc === "function") gc();
  }
  let ok = true;
  for (let r = 1; r < 20000; r += 2) if (o["young" + r] !== r) ok = false;
  show("pressure", ok + " " + Object.keys(o).length);
}

// A site that read a name of a dictionary reads it again after the name went and its slot was
// taken by another, interpreted, compiled and through the shared table.
{
  const o = big();
  o.alpha = "a";
  function readNamed(x) { return x.alpha; }
  function readKeyed(x, k) { return x[k]; }
  function has(x, k) { return (k in x) + "/" + x.hasOwnProperty(k); }
  let warm = "";
  for (let r = 0; r < 3000; r++) warm = readNamed(o) + readKeyed(o, "alpha") + has(o, "alpha");
  delete o.alpha;
  o.beta = "b";
  show("stale", warm + " | " + readNamed(o) + " " + readKeyed(o, "alpha") + " " + has(o, "alpha") + " " + readKeyed(o, "beta"));
  o.alpha = "again";
  show("again", readNamed(o) + " " + has(o, "alpha") + " " + tail(o, 2));
}

out.join("\n");
