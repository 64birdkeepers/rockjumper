// The array twins inlined for the array kind a call met, and right for every other kind that comes
// later.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};

const smis = () => [1, 2, 3, 4, 5, 6, 7, 8];
const doubles = () => [1.5, 2.5, 3.5, 4.5];
const mixed = () => [1, "two", { three: 3 }, 4.5, null, undefined, true];
const holey = () => [1, , 3, , 5, 6];
const strings = () => ["a", "bb", "ccc"];
const objects = () => [{ v: 1 }, { v: 2 }, { v: 3 }];

function runAll(a) {
  mix(a.some((v) => v < 0));
  mix(a.every((v) => v === v));
  mix(a.find((v) => v > 2));
  mix(a.findIndex((v) => v > 2));
  mix(a.findLast((v) => v !== undefined));
  mix(a.filter((v) => v).length);
  mix(a.map((v) => v).length);
  let s = 0;
  a.forEach((v) => { s += typeof v === "number" ? v : 1; });
  mix(s);
  mix(a.reduce((acc, v) => acc + (typeof v === "number" ? v : 1), 0));
  mix(a.reduceRight((acc, v) => acc + (typeof v === "number" ? v : 2), 0));
}

// Hot with smis, then every other kind comes to the same calls.
for (let i = 0; i < 3000; i++) runAll(smis());
for (const make of [doubles, mixed, holey, strings, objects, smis, doubles]) for (let i = 0; i < 40; i++) runAll(make());

// One site called on arrays of alternating kinds.
function some(a) { return a.some((v) => v > 3); }
for (let i = 0; i < 4000; i++) mix(some(i & 1 ? smis() : doubles()));
for (let i = 0; i < 100; i++) mix(some(i % 3 === 0 ? holey() : i % 3 === 1 ? mixed() : strings()));

// The callback widens the array under the loop, a double into smis, a string into doubles, a hole.
function widen(a, v) { let seen = 0; a.forEach((x, i) => { seen += typeof x === "number" ? x : 100; if (i === 1) a[3] = v; }); return seen; }
for (let i = 0; i < 3000; i++) mix(widen(smis(), 9));
mix(widen(smis(), 0.5));
mix(widen(smis(), "s"));
mix(widen(doubles(), "s"));
mix(widen(smis(), undefined));
function shrink(a) { return a.map((x, i) => { if (i === 0) a.length = 2; return x; }).length; }
for (let i = 0; i < 3000; i++) mix(shrink(smis()));
mix(shrink(doubles()));
function grow(a) { let n = 0; a.forEach((x, i) => { if (i < 2) a.push(0.25); n++; }); return n; }
for (let i = 0; i < 3000; i++) mix(grow(smis()));
mix(grow(doubles()));
function punch(a) { return a.some((x, i) => { if (i === 0) delete a[2]; return x === undefined; }); }
for (let i = 0; i < 3000; i++) mix(punch(smis()));
mix(punch(doubles()));

// Receivers that are no array, an array-like, a string, a typed array, an arguments object.
const arrayLike = { length: 3, 0: 7, 1: 8, 2: 9 };
for (let i = 0; i < 3000; i++) mix(smis().some((v) => v > 7));
mix(Array.prototype.some.call(arrayLike, (v) => v > 8));
mix(Array.prototype.every.call("abc", (v) => v >= "a"));
mix(Array.prototype.map.call("abc", (v) => v + v).join(""));
mix(Array.prototype.filter.call(new Uint8Array([1, 2, 3, 4]), (v) => v & 1).length);
mix((function () { return Array.prototype.find.call(arguments, (v) => v > 1); })(1, 2, 3));
function viaCall(x) { return Array.prototype.some.call(x, (v) => v > 1); }
for (let i = 0; i < 3000; i++) mix(viaCall([1, 2, 3]));
mix(viaCall(arrayLike));
mix(viaCall("12"));
mix(viaCall(new Float32Array([0.5, 2.5])));

// Sparse and huge-index arrays, and the prototype given elements.
const sparse = []; sparse[1000] = 5; sparse[5] = 1;
mix(sparse.some((v) => v > 4));
mix(sparse.filter(() => true).length);
Array.prototype[1] = "inherited";
mix(holey().some((v) => v === "inherited"));
mix(holey().map((v) => v).length);
delete Array.prototype[1];

// The twin called with a callback that is not a closure of the caller's.
const isBig = (v) => v > 4;
function named(a) { return a.some(isBig); }
for (let i = 0; i < 3000; i++) mix(named(smis()));
mix(named(doubles()));
mix(named([]));

print(t);
