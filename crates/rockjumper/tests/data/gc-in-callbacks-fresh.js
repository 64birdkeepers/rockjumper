var log = typeof print === 'function' ? print : console.log;
var sink = [];
function churn() { var a = []; for (var i = 0; i < 2000; i++) a.push({ i: i, s: 'z' + i, w: [i, i] }); sink[0] = a; sink[0] = null; }
function boom() { gc(); churn(); }
// Values made as they are handed over, held by nothing but the engine once handed.
function fresh(i) { return { n: i, s: 'v' + i + 'x'.repeat(i % 3) }; }
function freshIter(n, make) { make = make || fresh; return { [Symbol.iterator]() { var i = 0; return { next() { boom(); return i < n ? { value: make(i++), done: false } : { value: undefined, done: true }; } }; } }; }
function freshLike(n) { var o = {}; Object.defineProperty(o, 'length', { get() { boom(); return n; } }); for (var i = 0; i < n; i++) (function (i) { Object.defineProperty(o, i, { get() { boom(); return fresh(i); } }); })(i); return o; }
// An entry whose key and value are made as they are read, the value's getter collecting.
function freshEntry(i) { var e = {}; Object.defineProperty(e, 0, { get() { return fresh(i); } }); Object.defineProperty(e, 1, { get() { boom(); return fresh(i + 1); } }); return e; }
// An array-like whose elements are made as they are read and kept apart once written, each access collecting.
function likeFresh(n) { var o = { length: n }; var store = {}; for (var i = 0; i < n; i++) (function (i) { Object.defineProperty(o, i, { get() { boom(); return i in store ? store[i] : fresh(i); }, set(v) { boom(); store[i] = v; }, configurable: true }); })(i); o.store = store; return o; }
// An array whose species makes a target that collects in each define, while the walk holds what it defines.
function trapping(values) { var C = class extends Array { static get [Symbol.species]() { return function () { return new Proxy({}, { defineProperty(t, k, d) { boom(); return Reflect.defineProperty(t, k, d); } }); }; } }; return C.from(values); }
function sv(o) { return o && typeof o === 'object' ? (Array.isArray(o) ? '[' + o.map(sv).join(',') + ']' : 'n' in o ? o.n + o.s : '{' + Object.keys(o).map(k => k + ':' + sv(o[k])).join(',') + '}') : String(o); }
var cases = {
  groupBy: () => sv(Object.groupBy(freshIter(5), (x) => { boom(); return x.n % 2 ? 'odd' : 'even'; })),
  mapGroupBy: () => sv([...Map.groupBy(freshIter(5), (x) => { boom(); return x.n % 2; })].map(([k, v]) => [k, v])),
  mapCtor: () => sv([...new Map(freshIter(4, (i) => ['k' + i + 'k', fresh(i)])).values()]),
  setCtor: () => sv([...new Set(freshIter(4))]),
  arrayFrom: () => sv(Array.from(freshIter(4), (x) => { boom(); return fresh(x.n * 10); })),
  arrayFromLike: () => sv(Array.from(freshLike(4))),
  fromEntries: () => sv(Object.fromEntries(freshIter(3, (i) => ['e' + i + 'e', fresh(i)]))),
  spread: () => sv([...freshIter(4)]),
  destructure: () => { var [a, , b, ...rest] = freshIter(5); return sv([a, b, rest]); },
  callSpread: () => ((...xs) => sv(xs))(...freshIter(4)),
  newSpread: () => sv(new Array(...freshIter(3))),
  promiseAll: () => { Promise.all(freshIter(3)).then((vs) => { boom(); sink.push('all:' + sv(vs)); }); return 'queued'; },
  promiseAllSettled: () => { Promise.allSettled(freshIter(2)).then((vs) => { boom(); sink.push('settled:' + vs.map(v => sv(v.value)).join()); }); return 'queued'; },
  iterHelpers: () => sv(Iterator.from(freshIter(5)).map((x) => { boom(); return fresh(x.n + 100); }).filter((x) => x.n % 2).toArray()),
  iterFlatMap: () => sv(Iterator.from(freshIter(3)).flatMap((x) => freshIter(2, (j) => fresh(x.n * 10 + j))[Symbol.iterator]()).toArray()),
  sortObjects: () => sv(Array.from({ length: 12 }, (_, i) => fresh(11 - i)).sort((a, b) => { boom(); return a.n - b.n; })),
  sortStrings: () => Array.from({ length: 12 }, (_, i) => 's' + (11 - i) + 'q'.repeat(i)).sort().slice(0, 3).join(),
  mapFresh: () => sv([1, 2, 3, 4].map((x) => { boom(); return fresh(x); })),
  filterFresh: () => sv([1, 2, 3, 4].map(fresh).filter((x) => { boom(); return x.n > 1; })),
  flatMapFresh: () => sv([1, 2].flatMap((x) => { boom(); return [fresh(x), fresh(x * 10)]; })),
  reduceFresh: () => sv([1, 2, 3].reduce((acc, x) => { boom(); return { n: acc.n + x, s: acc.s + x }; }, fresh(0))),
  reviver: () => sv(JSON.parse('[1,[2,3],{"a":4}]', function (k, v) { boom(); return typeof v === 'number' ? fresh(v) : v; })),
  replacer: () => JSON.stringify({ a: 1, b: [2, 3] }, (k, v) => { boom(); return typeof v === 'number' ? 'r' + v + 'r' : v; }),
  replaceFn: () => 'a1b2c3'.replace(/\d/g, (d) => { boom(); return '<' + d + d + '>'; }),
  splitJoin: () => ('p,q,r,s' + ',t'.repeat(5)).split(',').map((s) => { boom(); return s + s; }).join('|'),
  stringConcatLoop: () => { var parts = []; for (var i = 0; i < 10; i++) { parts.push('part' + i); boom(); } return parts.join('').length + parts[9]; },
  weakMapFresh: () => { var keys = [fresh(1), fresh(2)]; var w = new WeakMap(freshIter(2, (i) => [keys[i], fresh(i + 50)])); boom(); return sv(keys.map((k) => w.get(k))); },
  generatorFresh: () => { function* g() { for (var i = 0; i < 3; i++) { var v = fresh(i); boom(); yield v; } } return sv([...g()]); },
  asyncFresh: () => { (async () => { var acc = []; for (var i = 0; i < 3; i++) { var v = fresh(i); await null; boom(); acc.push(v); } sink.push('async:' + sv(acc)); })(); return 'queued'; },
  taFromFresh: () => Array.from(Float64Array.from(freshIter(4), (x) => { boom(); return x.n + 0.5; })).join(),
  objectAssignFresh: () => { var src = {}; for (var i = 0; i < 5; i++) (function (i) { Object.defineProperty(src, 'k' + i, { get() { boom(); return fresh(i); }, enumerable: true }); })(i); return sv(Object.assign({}, src)); },
  entriesFresh: () => { var src = {}; for (var i = 0; i < 4; i++) (function (i) { Object.defineProperty(src, 'k' + i, { get() { boom(); return fresh(i); }, enumerable: true }); })(i); return sv(Object.entries(src)); },
  definePropsFresh: () => { var d = {}; for (var i = 0; i < 4; i++) (function (i) { Object.defineProperty(d, 'p' + i, { get() { boom(); return { value: fresh(i), enumerable: true }; }, enumerable: true }); })(i); return sv(Object.defineProperties({}, d)); },
  proxyOwnKeysFresh: () => Reflect.ownKeys(new Proxy({}, { ownKeys() { boom(); return ['a' + 1, 'b' + 2]; }, getOwnPropertyDescriptor() { boom(); return { value: 1, configurable: true, enumerable: true }; } })).join(),
  proxyKeysEntries: () => sv(Object.entries(new Proxy({ x: 1, y: 2 }, { get(t, k) { boom(); return fresh(t[k]); } }))),
  concatFresh: () => sv([fresh(0)].concat(freshLike(2), [fresh(9)])),
  applyFresh: () => ((...xs) => sv(xs)).apply(null, freshLike(3)),
  reflectApplyFresh: () => Reflect.apply((...xs) => sv(xs), null, freshLike(2)),
  boundFresh: () => { var f = function (a, b) { boom(); return sv([a, b, this]); }.bind(fresh(7), fresh(8)); return f(fresh(9)); },
  closureFresh: () => { var fs = [1, 2, 3].map((i) => { var o = fresh(i); return () => { boom(); return o; }; }); return sv(fs.map((f) => f())); },
  errorFresh: () => { try { throw fresh(3); } catch (e) { boom(); return sv(e); } },
  aggregateFresh: () => sv(new AggregateError(freshIter(2)).errors),
  flatMapSpeciesTrap: () => { var r = trapping([1, 2]).flatMap((x) => [fresh(x), [fresh(x * 10)]]); return sv([0, 1, 2, 3].map((k) => r[k])); },
  mapEntryGetters: () => sv([...new Map([freshEntry(3), freshEntry(5)])].map(([k, v]) => [k, v])),
  subclassMapEntryGetters: () => { var M = class extends Map { set(k, v) { boom(); return super.set(k, v); } }; return sv([...new M([freshEntry(7), freshEntry(9)])].map(([k, v]) => [k, v])); },
  shiftFresh: () => { var o = likeFresh(3); var first = Array.prototype.shift.call(o); return sv([first, o.store[0], o.store[1]]); },
  reverseFresh: () => { var o = likeFresh(4); Array.prototype.reverse.call(o); return sv([o.store[0], o.store[1], o.store[2], o.store[3]]); },
  popTrapFresh: () => { var t = [0, 0, 0]; var p = new Proxy(t, { get(tg, k, r) { return /^\d+$/.test(String(k)) ? fresh(Number(k)) : Reflect.get(tg, k, r); }, deleteProperty(tg, k) { boom(); return Reflect.deleteProperty(tg, k); } }); return sv(p.pop()); },
  flatSpeciesTrap: () => { var src = trapping([0, 1]); for (var i = 0; i < 2; i++) (function (i) { Object.defineProperty(src, i, { get() { return [fresh(i), [fresh(i + 5)]]; } }); })(i); var r = src.flat(2); return sv([0, 1, 2, 3].map((k) => r[k])); },
};
var results = [];
for (var name in cases) { var r; try { r = cases[name](); } catch (e) { r = 'threw ' + (e && e.constructor && e.constructor.name) + ': ' + (e && e.message); } results.push(name + ' = ' + r); }
Promise.resolve().then(() => null).then(() => null).then(() => null).then(() => { boom(); results.push('jobs = ' + sink.slice(1).join(' ')); log(results.join('\n')); });
