// `Set`, `Map`, `Array.from`, `Object.fromEntries` and spread over iterables, and every case the
// specification's walk must take.
const out = [];
const show = (v) => {
  if (v instanceof Map) return "Map(" + [...v].map(([k, x]) => show(k) + "=>" + show(x)).join() + ")";
  if (v instanceof Set) return "Set(" + [...v].map(show).join() + ")";
  if (Array.isArray(v)) return "[" + Array.from(v, show).join() + "]" + v.length;
  if (typeof v === "object" && v !== null) return "{" + Object.keys(v).map((k) => k + ":" + show(v[k])).join() + "}";
  if (typeof v === "number" && Object.is(v, -0)) return "-0";
  return String(v);
};
const attempt = (f) => { try { return f(); } catch (e) { return e.constructor.name; } };
function* gen() { yield 1; yield 2; yield 1; }
for (let r = 0; r < 3000; r++) {
  const res = [];
  const a = [3, 1, 2, 3, NaN, NaN, 0, -0, "x", "x", { k: 1 }];
  res.push(show(new Set(a)) + show(new Set([, 1, , 2])) + show(new Set([])) + show(new Set(null)) + show(new Set(undefined)));
  res.push(show(new Set("hello")) + show(new Set(gen())) + show(new Set(new Set([1, 2]))) + show(new Set(new Map([[1, 2]]))));
  res.push(show(new Map([[1, "a"], [2, "b"], [1, "c"], [NaN, 1], [-0, 2], [0, 3]])) + show(new Map([[1]])) + show(new Map([[1, 2, 3]])));
  res.push(show(new Map(new Map([[1, 2], [3, 4]]))) + show(new Map([{ 0: "x", 1: "y" }])) + show(new Map([[, 1]])) + show(new Map([[1, ,]])));
  res.push(attempt(() => new Map([1])) + attempt(() => new Map(["ab"])) + attempt(() => new Map([[1, 2], null])) + attempt(() => new Set(5)) + attempt(() => new Map({})));
  // An entry with a getter runs it, in order.
  const seen = [];
  const entry = []; Object.defineProperty(entry, 0, { get() { seen.push("k"); return "K"; } }); Object.defineProperty(entry, 1, { get() { seen.push("v"); return "V"; } });
  res.push(show(new Map([entry, [1, 2]])) + seen.join());
  // The adder is looked up once and called, so a subclass's or a patch's runs for every element.
  const added = [];
  class Counting extends Set { add(v) { added.push(v); return super.add(v); } }
  res.push(show(new Counting([5, 6, 5])) + added.join());
  class CountingMap extends Map { set(k, v) { added.push(k); return super.set(k, v); } }
  res.push(show(new CountingMap([[1, 2], [3, 4]])) + added.join());
  const realAdd = Set.prototype.add; let patched = 0;
  Set.prototype.add = function (v) { patched++; return realAdd.call(this, v); };
  res.push(show(new Set([1, 2, 3])) + patched);
  Set.prototype.add = realAdd;
  res.push(show(new Set([1, 2, 3])) + patched);
  // An adder that throws closes the iterator, an array has none to close.
  let closed = 0;
  const closing = { [Symbol.iterator]() { return { i: 0, next() { return { value: this.i++, done: this.i > 3 }; }, return() { closed++; return {}; } }; } };
  class Throwing extends Set { add(v) { if (v === 1) throw new RangeError("no"); return super.add(v); } }
  res.push(attempt(() => new Throwing(closing)) + closed + attempt(() => new Throwing([0, 1, 2])));
  // The array's iteration is the program's where it says so.
  const own = [1, 2, 3]; own[Symbol.iterator] = function* () { yield 9; yield 8; };
  res.push(show(new Set(own)) + show(Array.from(own)) + show([...own]) + show(new Map([[1, 2]].concat([]))));
  const savedValues = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { yield "patched"; };
  res.push(show(new Set([1, 2])) + show(Array.from([1, 2])) + show([...[1, 2]]));
  Array.prototype[Symbol.iterator] = savedValues;
  const ArrayIteratorProto = Object.getPrototypeOf([][Symbol.iterator]());
  const savedNext = ArrayIteratorProto.next;
  ArrayIteratorProto.next = function () { const r = savedNext.call(this); if (!r.done) r.value = "n" + r.value; return r; };
  res.push(show(new Set([1, 2])) + show(Array.from([1, 2])) + show(Array.from(new Set([7]).values())));
  ArrayIteratorProto.next = savedNext;
  res.push(show(new Set([1, 2])) + show(Array.from([1, 2])));
  // Array.from over each kind of source.
  const m = new Map([[1, "a"], [2, "b"]]);
  res.push(show(Array.from(new Set([3, 4, 3]))) + show(Array.from(m)) + show(Array.from(m.keys())) + show(Array.from(m.values())) + show(Array.from(m.entries())));
  res.push(show(Array.from("a\u{1F600}b")) + show(Array.from([1, , 3])) + show(Array.from([1, 2, 3], (x, i) => x * 10 + i)) + show(Array.from(gen())));
  res.push(show(Array.from({ length: 3 })) + show(Array.from({ length: 3, 0: "a", 2: "c" })) + show(Array.from({ length: 3 }, (_, i) => i * i)) + show(Array.from({})) + show(Array.from(5)) + show(Array.from(true)));
  res.push(show(Array.from([1, 2], function (x) { return x + this.add; }, { add: 10 })));
  res.push(attempt(() => Array.from([1], 5)) + attempt(() => Array.from(null)) + attempt(() => Array.from(undefined)) + attempt(() => Array.from([1], () => { throw new TypeError("mapper"); })));
  class Sub extends Array {}
  const viaSub = Sub.from(new Set([1, 2])); res.push(show(viaSub) + (viaSub instanceof Sub) + show(Sub.from({ length: 2 }, (_, i) => i)) + (Sub.from([1]) instanceof Sub));
  const viaObject = Array.from.call(Object, new Set([1, 2])); res.push(show(viaObject) + Array.isArray(viaObject));
  const viaPlain = Array.from.call(function () { return {}; }, [1, 2]); res.push(show(viaPlain));
  const viaNothing = Array.from.call(undefined, new Set([5])); res.push(show(viaNothing) + Array.isArray(viaNothing));
  const frozenSource = Object.freeze([1, 2]); res.push(show(Array.from(frozenSource)) + Object.isFrozen(Array.from(frozenSource)));
  // Spread, destructuring, Object.fromEntries and Promise.all see the same iteration.
  res.push(show([...new Set([1, 2, 2])]) + show([...m]) + show([...m.keys()]) + show([..."ab"]) + show([...gen()]) + Math.max(...new Set([4, 9, 2])));
  res.push(show(Object.fromEntries(m)) + show(Object.fromEntries([["a", 1], ["b", 2]])) + show(Object.fromEntries(new Map([["x", { y: 1 }]]))) + show(Object.fromEntries(gen().constructor === Object ? [] : [])) + attempt(() => Object.fromEntries([1])) + attempt(() => Object.fromEntries(5)));
  const [first, ...others] = new Set([1, 2, 3]); res.push(first + show(others));
  const big = new Set(); for (let i = 0; i < 200; i++) big.add(i * 3 % 101); res.push(big.size + ":" + Array.from(big).slice(0, 5) + ":" + new Set(Array.from(big)).size + ":" + new Map(Array.from(big, (x) => [x, x + 1])).size);
  if (r === 0 || r === 2999) out.push(res.join("\n"));
}
print(out.join("\n==\n"));
