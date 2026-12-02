// `Object.values` and `Object.entries` over plain layouts, and getters, deletions, symbols, proxies
// and primitives.
const out = [];
const show = (v) => JSON.stringify(v, (k, x) => (typeof x === "bigint" ? x + "n" : x === undefined ? "<undefined>" : x));
const sym = Symbol("s");
for (let r = 0; r < 3000; r++) {
  const res = [];
  const src = { a: 1, b: "two", c: [3], d: null, e: 5.5 };
  res.push(show(Object.values(src)) + show(Object.entries(src)));
  // The result is a new array every time, and so is every pair.
  const v1 = Object.values(src), v2 = Object.values(src);
  const e1 = Object.entries(src), e2 = Object.entries(src);
  res.push(String(v1 === v2) + String(e1 === e2) + String(e1[0] === e2[0]) + String(v1[2] === v2[2]));
  v1.push("more"); e1[0][1] = "changed"; e1.length = 1;
  res.push(show(Object.values(src)) + show(Object.entries(src)) + show(src));
  // An empty object, a small integer run, doubles, and a mixed kind each make their own array kind.
  res.push(show(Object.values({})) + show(Object.entries({})) + show(Object.values({ a: 1, b: 2 })) + show(Object.values({ a: 1.5, b: 2 })));
  // Order, names as added, symbols never, an index before the names.
  const mixed = { z: 1, [sym]: 2, y: 3, 7: 4, 2: 5 };
  res.push(show(Object.values(mixed)) + show(Object.entries(mixed)));
  // Non-enumerable and inherited names are left out.
  const hidden = Object.defineProperty({ k: 1 }, "h", { value: 2, enumerable: false });
  const heir = Object.create({ inherited: 1 }); heir.own = 2;
  res.push(show(Object.values(hidden)) + show(Object.entries(hidden)) + show(Object.values(heir)) + show(Object.entries(heir)));
  const hiddenOnly = Object.defineProperty({}, "h", { value: 2 });
  res.push(show(Object.values(hiddenOnly)) + show(Object.entries(hiddenOnly)));
  // A getter runs, once per read, in order, the result holds what it answered.
  let calls = 0;
  const withGetter = { first: 1, get g() { calls++; return "got" + calls; }, last: 3 };
  res.push(show(Object.values(withGetter)) + show(Object.entries(withGetter)) + calls);
  // A getter that changes the object under the walk, a name added is not visited, a name deleted is
  // not read.
  const changing = { a: 1, get b() { delete this.c; this.added = 1; return "b"; }, c: 3, d: 4 };
  res.push(show(Object.values(changing)));
  const changing2 = { a: 1, get b() { delete this.c; this.added = 1; return "b"; }, c: 3, d: 4 };
  res.push(show(Object.entries(changing2)));
  // A getter that makes a non-enumerable name of one still to come.
  const turning = { get a() { Object.defineProperty(this, "b", { enumerable: false }); return 1; }, b: 2, c: 3 };
  res.push(show(Object.values(turning)));
  // A deleted name, a re-added one, a configured one, a frozen object, a sealed one.
  const deleted = { p: 1, q: 2, r: 3 }; delete deleted.q;
  res.push(show(Object.values(deleted)) + show(Object.entries(deleted)));
  deleted.q = 4; res.push(show(Object.entries(deleted)));
  const frozen = Object.freeze({ f: 1, g: 2 }), sealed = Object.seal({ s: 1 });
  res.push(show(Object.values(frozen)) + show(Object.entries(sealed)));
  const readonly = Object.defineProperty({ k: 1 }, "ro", { value: 2, writable: false, enumerable: true });
  res.push(show(Object.entries(readonly)));
  // A class instance, one with an accessor on its prototype, one with a field added later.
  class Point { constructor(x, y) { this.x = x; this.y = y; } get len() { return this.x + this.y; } }
  const p = new Point(1, 2); res.push(show(Object.values(p)) + show(Object.entries(p)));
  p.z = 3; res.push(show(Object.entries(p)));
  class Box { #secret = 1; pub = 2; static s = 3; }
  res.push(show(Object.entries(new Box())) + show(Object.entries(Box)));
  // Many names, past what a layout is kept for.
  const many = {}; for (let i = 0; i < 40; i++) many["k" + i] = i;
  res.push(Object.values(many).length + ":" + Object.entries(many)[39].join("="));
  delete many.k5; res.push(Object.values(many).length + ":" + Object.entries(many)[5].join("="));
  // Values that are objects, functions, bigints, symbols, undefined, NaN and -0.
  const f = () => 1;
  res.push(show(Object.values({ f: f(), big: 5n, undef: undefined, nan: NaN, neg: -0, o: { n: 1 }, s: sym.description })));
  res.push(String(Object.values({ fn: f })[0] === f) + String(Object.entries({ sy: sym })[0][1] === sym) + Object.is(Object.values({ z: -0 })[0], -0));
  // Arrays, strings, primitives and exotic objects take the general walk.
  res.push(show(Object.values([1, , 3])) + show(Object.entries(["a", "b"])) + show(Object.values("ab")) + show(Object.entries("xy")));
  res.push(show(Object.values(5)) + show(Object.entries(true)) + show(Object.values(Object("q"))));
  const array = [1, 2]; array.extra = 3;
  res.push(show(Object.entries(array)));
  const args = (function () { return arguments; })(7, 8); res.push(show(Object.values(args)));
  const fn = function () {}; fn.own = 1; res.push(show(Object.entries(fn)));
  const date = new Date(0); date.own = 1; res.push(show(Object.entries(date)));
  res.push(show(Object.values(Object.create(null, { a: { value: 1, enumerable: true } }))));
  const nul = Object.create(null); nul.x = 1; nul.y = 2; res.push(show(Object.entries(nul)));
  // A proxy runs its traps in their order.
  const trace = [];
  const proxy = new Proxy({ a: 1, b: 2 }, {
    ownKeys(t) { trace.push("ownKeys"); return Reflect.ownKeys(t); },
    getOwnPropertyDescriptor(t, k) { trace.push("gopd " + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
    get(t, k, rc) { trace.push("get " + String(k)); return Reflect.get(t, k, rc); },
  });
  res.push(show(Object.values(proxy)) + show(Object.entries(proxy)) + trace.join(";"));
  // Undefined and null throw.
  for (const bad of [undefined, null]) {
    try { Object.values(bad); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
    try { Object.entries(bad); res.push("no throw"); } catch (e) { res.push(e.constructor.name); }
  }
  // The same object after a prototype change, and with an own `__proto__` name.
  const moved = { a: 1 }; Object.setPrototypeOf(moved, { b: 2 });
  res.push(show(Object.values(moved)) + show(Object.entries(moved)));
  const protoName = JSON.parse('{"__proto__": 5, "k": 1}');
  res.push(show(Object.values(protoName)) + show(Object.entries(protoName)));
  const protoLiteral = { __proto__: { inherited: 1 }, own: 2 };
  res.push(show(Object.values(protoLiteral)) + show(Object.entries(protoLiteral)));
  // A property that holds a double after holding a number of another kind.
  const wide = { n: 1 }; wide.n = 1.5; res.push(show(Object.values(wide)));
  wide.n = "s"; res.push(show(Object.entries(wide)));
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
