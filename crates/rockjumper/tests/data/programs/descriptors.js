// Property descriptors read and defined over every kind of subject and descriptor, run after run.
const out = [];
const show = (v) => JSON.stringify(v, (k, x) => (typeof x === "function" ? "fn:" + x.name : typeof x === "symbol" ? x.toString() : typeof x === "bigint" ? x + "n" : x === undefined ? "<undefined>" : x));
const shape = (d) => (d === undefined ? "none" : Reflect.ownKeys(d).join(",") + "|" + show(d));
const attempt = (f) => { try { return f(); } catch (e) { return e.constructor.name + ":" + String(e.message).slice(0, 40); } };
const sym = Symbol("s");
for (let r = 0; r < 3000; r++) {
  const res = [];
  const gd = Object.getOwnPropertyDescriptor, gds = Object.getOwnPropertyDescriptors;
  const o = { a: 1, b: "two", c: null, d: 4.5, 5: "five", [sym]: "sym", get g() { return 1; }, set s(v) {}, get gs() { return 2; }, set gs(v) {} };
  Object.defineProperty(o, "hidden", { value: 9, enumerable: false });
  Object.defineProperty(o, "fixed", { value: 8, writable: false, enumerable: true, configurable: false });
  Object.defineProperty(o, "lazy", { get: undefined, set: undefined, enumerable: false, configurable: true });
  for (const k of ["a", "b", "c", "d", 5, "5", sym, "g", "s", "gs", "hidden", "fixed", "lazy", "missing", "toString", "__proto__"]) res.push(String(typeof k === "symbol" ? "sym" : k) + " " + shape(gd(o, k)));
  // The result is a new, ordinary, extensible object with the keys the specification orders, owned
  // by nobody.
  const d1 = gd(o, "a"), d2 = gd(o, "a");
  res.push(String(d1 === d2) + String(Object.getPrototypeOf(d1) === Object.prototype) + Object.isExtensible(d1) + Object.isFrozen(d1) + Object.keys(d1).join(","));
  d1.value = 99; d1.extra = 1; delete d1.writable; res.push(shape(gd(o, "a")) + shape(d1) + shape(d2));
  const dg = gd(o, "g"); res.push(typeof dg.get + typeof dg.set + String(dg.get === gd(o, "g").get) + dg.get() + ("get" in dg) + ("value" in dg));
  // Arrays, functions, classes, strings, typed arrays, arguments, proxies, builtins.
  const arr = [1, , 3]; arr.extra = "x";
  res.push(shape(gd(arr, "length")) + shape(gd(arr, 0)) + shape(gd(arr, 1)) + shape(gd(arr, "extra")) + shape(gd(arr, "3")));
  const frozenArray = Object.freeze([1, 2]); res.push(shape(gd(frozenArray, 0)) + shape(gd(frozenArray, "length")));
  function f(a, b) {} class K { static s = 1; m() {} get acc() { return 1; } static sm() {} }
  res.push(shape(gd(f, "length")) + shape(gd(f, "name")) + shape(gd(f, "prototype")) + shape(gd(f.prototype, "constructor")) + shape(gd(() => 1, "prototype")));
  res.push(shape(gd(K, "s")) + shape(gd(K, "prototype")) + shape(gd(K.prototype, "m")) + shape(gd(K.prototype, "acc")) + shape(gd(K, "sm")) + shape(gd(K, "name")));
  res.push(shape(gd("abc", 1)) + shape(gd("abc", "length")) + shape(gd(new String("ab"), 0)) + shape(gd("abc", 5)) + shape(gd(5, "toFixed")) + shape(gd(true, "x")));
  res.push(shape(gd(new Uint8Array([7, 8]), 1)) + shape(gd(new Uint8Array(2), 2)) + shape(gd(new Float64Array(1), "length")));
  res.push((function (a, b) { return shape(gd(arguments, 0)) + shape(gd(arguments, "length")) + shape(gd(arguments, "callee")); })(1, 2));
  res.push(shape(gd(Math, "PI")) + shape(gd(Object.prototype, "toString")) + shape(gd(Array.prototype, "length")) + shape(gd(globalThis, "Math")) + shape(gd(globalThis, "undefined")) + shape(gd(Symbol, "iterator")));
  const log = []; const px = new Proxy({ a: 1 }, { getOwnPropertyDescriptor(t, k) { log.push(String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } });
  res.push(shape(gd(px, "a")) + shape(gd(px, "zz")) + log.join());
  const px2 = new Proxy({}, { getOwnPropertyDescriptor() { return { value: 5, configurable: true }; } });
  res.push(shape(gd(px2, "q")));
  res.push(attempt(() => gd(null, "a")) + attempt(() => gd(undefined, "a")) + attempt(() => Reflect.getOwnPropertyDescriptor(1, "a")) + shape(Reflect.getOwnPropertyDescriptor(o, "d")));
  res.push(attempt(() => gd(o, { toString() { throw new RangeError("key"); } })));
  // getOwnPropertyDescriptors, every key, symbols too, in order.
  res.push(Reflect.ownKeys(gds(o)).map(String).join() + show(Object.keys(gds({ x: 1, y: 2 })).length) + shape(gds({ x: 1 }).x));
  const withAccessors = gds(Object.defineProperties({}, { p: { get() { return 1; }, enumerable: true }, q: { value: 2 } })); res.push(shape(withAccessors.p) + shape(withAccessors.q));
  // The other way, partial, inherited and malformed descriptors, the order the fields are read in.
  const t1 = {}; Object.defineProperty(t1, "x", {}); Object.defineProperty(t1, "y", { value: 1 }); Object.defineProperty(t1, "z", { value: 2, enumerable: true });
  res.push(shape(gd(t1, "x")) + shape(gd(t1, "y")) + shape(gd(t1, "z")));
  res.push(attempt(() => Object.defineProperty(t1, "z", {})) + attempt(() => Object.defineProperty(t1, "z", { writable: true })) + attempt(() => Object.defineProperty(t1, "z", { value: 3, writable: true })) + shape(gd(t1, "z")));
  const t2 = {}; Object.defineProperty(t2, "g", { get() { return 7; }, configurable: true }); Object.defineProperty(t2, "g", { set(v) {} }); res.push(shape(gd(t2, "g")));
  Object.defineProperty(t2, "g", { value: 1 }); res.push(shape(gd(t2, "g")));
  const inherited = Object.create({ value: "inh", enumerable: true, writable: true, configurable: true }); const t3 = {}; Object.defineProperty(t3, "i", inherited); res.push(shape(gd(t3, "i")));
  const seen = []; const spy = {};
  for (const name of ["enumerable", "configurable", "value", "writable", "get", "set"]) Object.defineProperty(spy, name, { get() { seen.push(name); return name === "get" || name === "set" ? undefined : true; }, enumerable: true });
  const t4 = {}; res.push(attempt(() => Object.defineProperty(t4, "k", spy)) + seen.join());
  const spy2 = {}; seen.length = 0; for (const name of ["enumerable", "configurable", "get", "set"]) Object.defineProperty(spy2, name, { get() { seen.push(name); return name === "get" || name === "set" ? function () {} : false; } });
  res.push(attempt(() => Object.defineProperty({}, "k", spy2)) + seen.join());
  const hasLog = []; const trapped = new Proxy({ value: 1 }, { has(t, k) { hasLog.push("has " + k); return k in t; }, get(t, k) { hasLog.push("get " + String(k)); return t[k]; } });
  res.push(attempt(() => Object.defineProperty({}, "k", trapped)) + hasLog.join());
  res.push([attempt(() => Object.defineProperty({}, "k", 1)), attempt(() => Object.defineProperty({}, "k", null)), attempt(() => Object.defineProperty({}, "k", undefined)), attempt(() => Object.defineProperty({}, "k", "s")),
    attempt(() => Object.defineProperty({}, "k", { get: 1 })), attempt(() => Object.defineProperty({}, "k", { set: "x" })), attempt(() => Object.defineProperty({}, "k", { get() {}, value: 1 })),
    attempt(() => Object.defineProperty({}, "k", { set() {}, writable: true })), attempt(() => Object.defineProperty({}, "k", { get: undefined, set: undefined })), attempt(() => Object.defineProperty(1, "k", {})),
    attempt(() => Object.defineProperty(Object.freeze({}), "k", { value: 1 })), attempt(() => Object.defineProperty(Object.freeze({ k: 1 }), "k", { value: 1 })), attempt(() => Object.defineProperty(Object.freeze({ k: 1 }), "k", { value: 2 }))].join("|"));
  // A function, an array and a boxed value are descriptors too, a descriptor read back defines the
  // same property.
  const fnDesc = function () {}; fnDesc.value = "from function"; fnDesc.enumerable = true; res.push(shape(gd(Object.defineProperty({}, "k", fnDesc), "k")));
  const t5 = {}; for (const key of Reflect.ownKeys(o)) Object.defineProperty(t5, key, gd(o, key)); res.push(Reflect.ownKeys(t5).map(String).join() + show(Reflect.ownKeys(t5).map((key) => shape(gd(t5, key)) === shape(gd(o, key)))));
  const t6 = Object.create(null, gds(o)); res.push(Reflect.ownKeys(t6).length + "" + shape(gd(t6, "gs")));
  const t7 = Object.defineProperties({}, { a: { value: 1, enumerable: true }, b: { get() { return 2; }, enumerable: true } }); res.push(show(t7) + shape(gd(t7, "b")));
  const t8 = Object.create({}, { a: { value: 1 }, b: { value: 2, enumerable: true } }); res.push(show(t8) + Object.keys(t8));
  res.push(String(Reflect.defineProperty({}, "k", { value: 1 })) + String(Reflect.defineProperty(Object.freeze({}), "k", { value: 1 })) + attempt(() => Reflect.defineProperty({}, "k", 1)));
  // Numbers, bigints, symbols, functions, objects, undefined and NaN as values.
  res.push(show(Object.values(gds({ n: 1, f: 1.5, b: 2n, s: "s", u: undefined, nan: NaN, o: { z: 1 }, l: [1, 2], fn() {} })).map((d) => d.value)));
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
