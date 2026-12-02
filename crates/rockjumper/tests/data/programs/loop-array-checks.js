// What a storing loop asks of its array once (`opt::hoist` lifts `CheckArray` and `CheckHoleFill`),
// and every case that breaks it.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 3000; r++) f(...rest); return f(...rest); }
function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s = (s * 31 + (a[i] === undefined ? -1 : a[i])) | 0; return s; }

// The plain loop, holes of a `new Array(n)` filled in order, with numbers of three kinds.
function fillInts(n) { const a = new Array(n); for (let j = 0; j < n; j++) a[j] = j; return a; }
function fillDoubles(n) { const a = new Array(n); for (let j = 0; j < n; j++) a[j] = j + 0.5; return a; }
function fillMixed(n) { const a = new Array(n); for (let j = 0; j < n; j++) a[j] = j & 1 ? j : j + 0.25; return a; }
function fillBackwards(n) { const a = new Array(n); for (let j = n - 1; j >= 0; j--) a[j] = j * 3; return a; }
function fillEveryThird(n) { const a = new Array(n); for (let j = 0; j < n; j += 3) a[j] = j; return a; }
out.push(sum(warm(fillInts, 40)), sum(warm(fillDoubles, 40)), sum(warm(fillMixed, 40)), sum(warm(fillBackwards, 40)), sum(warm(fillEveryThird, 40)));

// A row stored into in a loop within a loop, the row is the same on every turn of the inner one.
function rows(n, m) {
  const t = new Array(n);
  for (let i = 0; i < n; i++) t[i] = new Array(m);
  for (let i = 0; i < n; i++) { const row = t[i]; for (let j = 0; j < m; j++) row[j] = i * m + j; }
  let s = 0;
  for (let i = 0; i < n; i++) s = (s * 7 + sum(t[i])) | 0;
  return s;
}
out.push(warm(rows, 6, 9), rows(3, 40), rows(1, 1), rows(0, 5));

// The array is another one after the turn that swaps it, nothing about the first was asked of the
// second.
function swapsArrays(n) {
  let a = new Array(n); const b = [1, 2, 3]; const c = new Array(n);
  for (let j = 0; j < n; j++) { a[j] = j; if (j === 4) a = b; if (j === 8) a = c; }
  return [sum(a), sum(b), sum(c)].join(",");
}
out.push(warm(swapsArrays, 20), swapsArrays(5), swapsArrays(9));

// The loop gives the array a name, its layout moves under the stores that follow.
function namesIt(n, at) {
  const a = new Array(n);
  for (let j = 0; j < n; j++) { a[j] = j; if (j === at) a.tag = "named"; }
  return sum(a) + ":" + a.tag + ":" + Object.keys(a).length;
}
out.push(warm(namesIt, 20, 99), namesIt(20, 3), namesIt(20, 0), namesIt(20, 19));

// Frozen, sealed and non-extensible arrays, a store is ignored, or fills nothing, each is made
// before the loop.
function fillsAfter(make, n) { const a = make(n); for (let j = 0; j < n; j++) a[j] = j + 100; return sum(a) + ":" + a.length; }
const frozen = (n) => Object.freeze(new Array(n));
const sealed = (n) => Object.seal(new Array(n));
const closed = (n) => Object.preventExtensions(new Array(n));
const open = (n) => new Array(n);
for (const make of [open, frozen, sealed, closed, open]) out.push(warm(fillsAfter, make, 12), fillsAfter(make, 12));

// Something that is no array, written through an index in a loop.
function fillsObject(o, n) { for (let j = 0; j < n; j++) o[j] = j; return Object.keys(o).length + ":" + o.length; }
const plain = () => ({});
const inherits = () => Object.create(Array.prototype);
const classy = () => new (class Rows extends Array {})(0);
for (const make of [plain, inherits, classy, plain]) out.push(warm((o, n) => fillsObject(o, n), make(), 7), fillsObject(make(), 7));

// A typed array through the function that was warmed on plain arrays.
function fillAny(a, n) { for (let j = 0; j < n; j++) a[j] = j * 2; return a; }
out.push(sum(warm(fillAny, new Array(10), 10)), sum(fillAny(new Float64Array(10), 10)), sum(fillAny(new Int32Array(10), 10)), sum(fillAny(new Array(10), 10)));

// Entered part-way through on a first, long call.
function longFill(n) { const a = new Array(n); for (let j = 0; j < n; j++) a[j] = j; return a; }
out.push(sum(longFill(200000)), sum(longFill(10)), sum(longFill(0)));

// The prototype holds an element, holes read it, and a store into one runs its setter. Last,
// since the protector does not come back.
let setterRuns = 0;
Object.defineProperty(Array.prototype, 3, { configurable: true, get() { return "proto-3"; }, set(v) { setterRuns += v; } });
function fillOverProto(n) { const a = new Array(n); for (let j = 0; j < n; j++) a[j] = j + 1; return a; }
const withProto = warm(fillOverProto, 8);
out.push(withProto[3], withProto.length, setterRuns > 0, Object.keys(withProto).length);
delete Array.prototype[3];

print(out.join(" "));
