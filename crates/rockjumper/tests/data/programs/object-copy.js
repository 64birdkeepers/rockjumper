// `Object.assign` and object spread over plain layouts, and accessors, mutating setters, read-only
// targets, proxies and symbols.
const out = [];
const log = [];
const show = (o) => JSON.stringify(o, (k, v) => (typeof v === "bigint" ? v + "n" : v)) + "|" + Reflect.ownKeys(o).map(String).join(",");
const sym = Symbol("s");
for (let r = 0; r < 3000; r++) {
  const res = [];
  const src = { a: 1, b: "two", c: [3], d: null, e: 5.5 };
  res.push(show(Object.assign({}, src)));
  res.push(show({ ...src }));
  res.push(show({ x: 0, ...src, a: 9 }));
  res.push(show({ ...src, b: 7 }));
  res.push(show(Object.assign({ a: 0, z: 1 }, src)));
  const { a, ...rest } = src; res.push(a + show(rest));
  const { b: bb, d: dd, ...rest2 } = src; res.push(bb + String(dd) + show(rest2));
  // Order, names as added, symbols after them, an index before them.
  const mixed = { z: 1, [sym]: 2, y: 3, 7: 4, 2: 5 };
  res.push(show({ ...mixed }) + show(Object.assign({}, mixed)));
  // Non-enumerable and inherited names are not copied.
  const hidden = Object.defineProperty({ k: 1 }, "h", { value: 2, enumerable: false });
  const heir = Object.create({ inherited: 1 }); heir.own = 2;
  res.push(show({ ...hidden }) + show(Object.assign({}, heir)));
  // Getters run, once, in order, on the source, the copy holds their values.
  let calls = 0;
  const withGetter = { first: 1, get g() { calls++; return "got" + calls; }, last: 3 };
  res.push(show({ ...withGetter }) + show(Object.assign({}, withGetter)) + calls);
  // A setter on the target runs for assign and is bypassed by spread.
  const seen = [];
  const withSetter = { set a(v) { seen.push("a=" + v); }, b: 0 };
  Object.assign(withSetter, { a: 1, b: 2, c: 3 });
  res.push(seen.join() + show(withSetter));
  const protoSetter = Object.create({ set p(v) { seen.push("p=" + v); } });
  Object.assign(protoSetter, { p: 1, q: 2 });
  res.push(seen.join() + show(protoSetter));
  // A setter that changes the source, what is left is read as it stands then.
  const changing = { one: 1, two: 2, three: 3, four: 4 };
  const trap = { set one(v) { delete changing.two; changing.three = "changed"; changing.five = 5; }, two: 0 };
  Object.assign(trap, changing);
  res.push(show(trap));
  // A read-only name on the chain, a frozen target, one that takes no more.
  const readOnly = Object.create(Object.defineProperty({}, "ro", { value: 1, writable: false }));
  try { Object.assign(readOnly, { ro: 2 }); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
  try { Object.assign(Object.freeze({ f: 1 }), { f: 2 }); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
  try { Object.assign(Object.preventExtensions({ f: 1 }), { g: 2 }); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
  res.push(show({ ...Object.freeze({ f: 1 }) }));
  // Targets that are not plain.
  const arrayTarget = Object.assign([1, 2], { 0: "a", 5: "b", length: 3, k: "v" }); res.push(show(arrayTarget));
  const functionTarget = Object.assign(function f() {}, { name2: 1, extra: 2 }); res.push(functionTarget.name2 + "" + functionTarget.extra);
  const proxyLog = []; const proxied = new Proxy({}, { set(t, k, v) { proxyLog.push(String(k)); t[k] = v; return true; }, defineProperty(t, k, d) { proxyLog.push("def " + String(k)); return Reflect.defineProperty(t, k, d); } });
  Object.assign(proxied, { p: 1, q: 2 }); res.push(proxyLog.join() + show({ ...proxied }));
  // Sources that are not plain.
  res.push(show(Object.assign({}, "ab", [7], null, undefined, 5, true)));
  res.push(show({ ...[1, 2], ..."xy", ...null, ...undefined, ...5 }));
  res.push(show({ ...new Map([[1, 2]]), ...new Set([1]) }) + show({ ...function g() {} }));
  const proxySource = new Proxy({ a: 1, b: 2 }, { ownKeys(t) { log.length = 0; log.push("ownKeys"); return Reflect.ownKeys(t); }, get(t, k) { log.push("get " + String(k)); return t[k]; } });
  res.push(show({ ...proxySource }) + log.join());
  // `__proto__` as an own name copies as a name when spread, and runs the setter when assigned.
  const protoName = JSON.parse('{"__proto__": {"inherited": 1}, "x": 2}');
  res.push(show({ ...protoName }) + Object.getPrototypeOf({ ...protoName }) === Object.prototype);
  const assigned = Object.assign({}, protoName); res.push(String(assigned.inherited) + Object.keys(assigned));
  // Primitive and symbol-valued properties, bigints, holes of the plain kind.
  res.push(show({ ...{ big: 5n, undef: undefined, nan: NaN, neg: -0, [sym]: sym.description } }));
  // The same source through a constructor-made layout and through a dictionary-like one.
  class Point { constructor(x, y) { this.x = x; this.y = y; } }
  res.push(show({ ...new Point(1, 2) }) + show(Object.assign(new Point(0, 0), new Point(3, 4))));
  const many = {}; for (let i = 0; i < 40; i++) many["k" + i] = i;
  delete many.k5; res.push(Object.keys({ ...many }).length + ":" + Object.keys(Object.assign({}, many)).length);
  // A setter on the target that reconfigures the source in the middle of the walk, the keys were
  // listed first, but whether each is enumerable is asked when its turn comes.
  const reconfigured = (change) => {
    const source = { k1: 1 };
    Object.defineProperty(source, "k2", { value: 2, enumerable: false, configurable: true });
    source.k3 = 3;
    const target = { set k1(v) { change(source); } };
    Object.assign(target, source);
    return show(target) + show(source);
  };
  res.push(reconfigured((s) => Object.defineProperty(s, "k2", { enumerable: true })));
  res.push(reconfigured((s) => Object.defineProperty(s, "k3", { enumerable: false })));
  res.push(reconfigured((s) => { delete s.k3; }));
  res.push(reconfigured((s) => { s.k4 = 4; }));
  res.push(reconfigured((s) => { s[5] = 5; }));
  res.push(reconfigured((s) => Object.defineProperty(s, "k2", { value: 20, enumerable: true })));
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
