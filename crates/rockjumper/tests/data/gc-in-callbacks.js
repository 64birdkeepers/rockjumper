var log = typeof print === 'function' ? print : console.log;
var sink = [];
function churn() { var a = []; for (var i = 0; i < 1500; i++) a.push({ i: i, s: 'x' + i, d: i + 0.5 }); sink[0] = a; sink[0] = null; }
function boom() { gc(); churn(); }
function hN(v) { return { valueOf() { boom(); return v; } }; }
function hS(v) { return { toString() { boom(); return v; }, valueOf() { boom(); return v; } }; }
function hIter(values) { return { [Symbol.iterator]() { var i = 0; return { next() { boom(); return i < values.length ? { value: values[i++], done: false } : { value: undefined, done: true }; }, return() { boom(); return {}; } }; } }; }
function hLike(values) { var o = {}; Object.defineProperty(o, 'length', { get() { boom(); return values.length; } }); values.forEach(function (v, i) { Object.defineProperty(o, i, { get() { boom(); return v; }, enumerable: true }); }); return o; }
function hProxy(target) { return new Proxy(target, { get(t, k, r) { boom(); return Reflect.get(t, k, r); }, has(t, k) { boom(); return Reflect.has(t, k); }, ownKeys(t) { boom(); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { boom(); return Reflect.getOwnPropertyDescriptor(t, k); }, set(t, k, v, r) { boom(); return Reflect.set(t, k, v, r); }, defineProperty(t, k, d) { boom(); return Reflect.defineProperty(t, k, d); }, deleteProperty(t, k) { boom(); return Reflect.deleteProperty(t, k); }, getPrototypeOf(t) { boom(); return Reflect.getPrototypeOf(t); } }); }
function hOpts(o) { var r = {}; for (var k of Object.keys(o)) (function (k) { Object.defineProperty(r, k, { get() { boom(); return o[k]; }, enumerable: true }); })(k); return r; }
function speciesArray() { var a = [1, 2, 3, 4]; a.constructor = { [Symbol.species]: function (n) { boom(); return new Array(n); } }; return a; }
function show(v) { try { if (typeof v === 'symbol') return v.toString(); if (v && typeof v === 'object') { if (Array.isArray(v) || ArrayBuffer.isView(v)) return '[' + Array.prototype.map.call(v, show).join(',') + ']'; if (v instanceof Map || v instanceof Set) return v.constructor.name + '(' + [...v].map(show).join(',') + ')'; return '{' + Object.keys(v).map(k => k + ':' + show(v[k])).join(',') + '}'; } return String(v); } catch (e) { return '<' + e.constructor.name + '>'; } }
var cases = {
  padStart: () => 'abc'.padStart(hN(8), hS('xy')), split: () => 'a,b,c'.split(hS(','), hN(2)), replaceStr: () => 'aXbX'.replace(hS('X'), hS('-')),
  replaceAllFn: () => 'aXbX'.replaceAll('X', () => { boom(); return '+'; }), slice: () => 'abcdef'.slice(hN(1), hN(4)), indexOf: () => 'abcabc'.indexOf(hS('c'), hN(3)),
  normalize: () => 'é'.normalize(hS('NFD')).length, repeat: () => 'ab'.repeat(hN(3)), at: () => 'abc'.at(hN(-1)), substring: () => 'abcdef'.substring(hN(4), hN(1)),
  startsWith: () => 'abcdef'.startsWith(hS('cd'), hN(2)), concat: () => 'a'.concat(hS('b'), hS('c')), raw: () => String.raw({ raw: hLike(['x', 'y', 'z']) }, hS('1'), hS('2')),
  fromCharCode: () => String.fromCharCode(hN(65), hN(66)), fromCodePoint: () => String.fromCodePoint(hN(0x1F600)).length, localeCompare: () => 'a'.localeCompare(hS('b')),
  arrayFromIter: () => Array.from(hIter([1, 2, 3]), (x) => { boom(); return x * 2; }), arrayFromLike: () => Array.from(hLike(['a', 'b'])), concatProxy: () => [0].concat(hProxy([1, 2])),
  join: () => [1, 2, 3].join(hS('-')), splice: () => { var a = [1, 2, 3, 4, 5]; return a.splice(hN(1), hN(2), hS('x')).concat(a); }, indexOfFrom: () => [1, 2, 3, 2].indexOf(2, hN(2)),
  lastIndexOf: () => [1, 2, 3, 2].lastIndexOf(2, hN(2)), fill: () => new Array(5).fill(hS('f'), hN(1), hN(3)), copyWithin: () => [1, 2, 3, 4, 5].copyWithin(hN(0), hN(3)),
  sort: () => [3, 1, 2, 5, 4].sort((a, b) => { boom(); return a - b; }), map: () => [1, 2, 3].map((x) => { boom(); return { x }; }).map(o => o.x),
  reduce: () => [1, 2, 3].reduce((s, x) => { boom(); return s + x; }, hN(10)), flat: () => [1, [2, [3, [4]]]].flat(hN(2)), flatMap: () => [1, 2].flatMap((x) => { boom(); return [x, x]; }),
  toSorted: () => [3, 1, 2].toSorted((a, b) => { boom(); return b - a; }), toSpliced: () => [1, 2, 3, 4].toSpliced(hN(1), hN(1), 9), with: () => [1, 2, 3].with(hN(1), hS('w')),
  species: () => speciesArray().map((x) => x + 1), speciesFilter: () => speciesArray().filter((x) => x > 1), speciesSlice: () => speciesArray().slice(1), speciesSplice: () => speciesArray().splice(1, 2),
  protoOnProxy: () => Array.prototype.map.call(hProxy([1, 2, 3]), (x) => x * 3), joinOnLike: () => Array.prototype.join.call(hLike(['p', 'q']), hS('+')), reverseProxy: () => Array.prototype.reverse.call(hProxy([1, 2, 3])),
  assign: () => Object.assign({}, hProxy({ a: 1, b: 2 })), entries: () => Object.entries(hProxy({ a: 1, b: 2 })), fromEntries: () => Object.fromEntries(hIter([['a', 1], ['b', hS('x')]])),
  defineProps: () => Object.defineProperties({}, { a: hOpts({ value: 1, enumerable: true }), b: hOpts({ get() { return 2; }, enumerable: true }) }), descriptors: () => Object.keys(Object.getOwnPropertyDescriptors(hProxy({ a: 1 }))),
  groupBy: () => Object.groupBy(hIter([1, 2, 3, 4]), (x) => { boom(); return x % 2 ? 'odd' : 'even'; }), stringify: () => JSON.stringify({ a: { toJSON() { boom(); return [1, 2]; } }, b: 3 }, (k, v) => { boom(); return v; }, hN(2)),
  parse: () => JSON.parse('{"a":[1,{"b":2}],"c":"d"}', function (k, v) { boom(); return v; }), mapIter: () => new Map(hIter([['k', 1], ['j', 2]])), setIter: () => new Set(hIter([1, 2, 2, 3])),
  setUnion: () => new Set([1, 2]).union({ size: 2, has(v) { boom(); return v === 3; }, keys() { return hIter([3, 4])[Symbol.iterator](); } }), setIsSubset: () => new Set([1]).isSubsetOf({ get size() { boom(); return 3; }, has(v) { boom(); return true; }, keys() { return [][Symbol.iterator](); } }),
  mapGroupBy: () => Map.groupBy(hIter([1, 2, 3]), (x) => { boom(); return x % 2; }), weakMap: () => { var k = {}; var w = new WeakMap(hIter([[k, 1]])); boom(); return w.get(k); },
  taFromIter: () => new Uint8Array(hIter([1, 2, 300])), taFrom: () => Float64Array.from(hLike([1.5, 2.5]), (x) => { boom(); return x * 2; }), taSet: () => { var t = new Int16Array(4); t.set(hLike([7, 8]), hN(1)); return t; },
  taFill: () => new Uint32Array(4).fill(hN(9), hN(1), hN(3)), taSort: () => new Int8Array([3, -1, 2]).sort((a, b) => { boom(); return a - b; }), taSubarray: () => new Uint8Array([1, 2, 3, 4]).subarray(hN(1), hN(3)),
  taSlice: () => new Uint8Array([1, 2, 3, 4]).slice(hN(1)), taJoin: () => new Uint8Array([1, 2]).join(hS(';')), taWith: () => new Uint8Array([1, 2]).with(hN(0), hN(5)), taIndexOf: () => new Uint8Array([5, 6, 5]).lastIndexOf(5, hN(1)),
  dataView: () => { var d = new DataView(new ArrayBuffer(16)); d.setFloat64(hN(8), hN(2.5)); return d.getFloat64(hN(8)); }, abSlice: () => new ArrayBuffer(16).slice(hN(4), hN(12)).byteLength,
  abResize: () => { var b = new ArrayBuffer(8, { maxByteLength: hN(64) }); b.resize(hN(32)); return b.byteLength; }, abTransfer: () => new ArrayBuffer(8).transfer(hN(16)).byteLength,
  toFixed: () => (1.23456).toFixed(hN(3)), toStringRadix: () => (255).toString(hN(16)), toPrecision: () => (1234.5).toPrecision(hN(2)), mathMax: () => Math.max(hN(3), hN(7), hN(5)), hypot: () => Math.hypot(hN(3), hN(4)),
  bigint: () => BigInt(hS('12345678901234567890')) * 2n, asIntN: () => BigInt.asIntN(hN(8), 255n), lastIndex: () => { var r = /a/g; r.lastIndex = hN(1); return r.exec('aaa').index; },
  customExec: () => { var r = /x/g; r.exec = function (s) { boom(); return null; }; return 'xx'.replace(r, 'y'); }, regexSplit: () => 'a1b2c'.split(/(\d)/, hN(4)), matchAll: () => [...'a1b2'.matchAll(/\d/g)].map(m => { boom(); return m[0]; }),
  flagsGetter: () => Object.getOwnPropertyDescriptor(RegExp.prototype, 'flags').get.call(hProxy({ global: true, sticky: false })), apply: () => Math.max.apply(null, hLike([1, 9, 3])), bindName: () => { var f = function () {}; Object.defineProperty(f, 'name', { get() { boom(); return 'nm'; } }); return f.bind(null).name; },
  reflectConstruct: () => Reflect.construct(Array, hLike([1, 2])), ownKeys: () => Reflect.ownKeys(hProxy({ a: 1, [Symbol('s')]: 2 })).length, dateParts: () => new Date(hN(2020), hN(1), hN(3)).getDate(), dateSet: () => { var d = new Date(0); d.setFullYear(hN(2001)); return d.getUTCFullYear(); },
  dateUTC: () => Date.UTC(hN(2000), hN(0)), toLocale: () => typeof new Date(0).toLocaleString(hS('en-US'), hOpts({ timeZone: 'UTC', year: 'numeric' })), numberFormat: () => new Intl.NumberFormat(hS('en'), hOpts({ maximumFractionDigits: 1 })).format(hN(1.25)),
  dtf: () => new Intl.DateTimeFormat('en', hOpts({ timeZone: 'UTC' })).format(hN(0)), collator: () => new Intl.Collator(hS('de')).compare(hS('ä'), hS('z')), segmenter: () => [...new Intl.Segmenter('en', hOpts({ granularity: 'word' })).segment(hS('hi there'))].length,
  listFormat: () => new Intl.ListFormat('en').format(hIter(['a', 'b'])), pluralRules: () => new Intl.PluralRules('en').select(hN(1)), errorCause: () => new Error(hS('m'), { get cause() { boom(); return 'c'; } }).cause,
  aggregate: () => new AggregateError(hIter([1, 2]), hS('agg')).errors.length, captureStack: () => { var o = {}; Error.captureStackTrace(o); boom(); return typeof o.stack; }, iterHelpers: () => Iterator.from(hIter([1, 2, 3, 4])).map((x) => { boom(); return x * 2; }).filter((x) => x > 2).take(hN(2)).toArray(),
  iterFlatMap: () => Iterator.from(hIter([1, 2])).flatMap((x) => hIter([x, x])[Symbol.iterator]()).toArray(), iterReduce: () => Iterator.from(hIter([1, 2, 3])).reduce((s, x) => { boom(); return s + x; }), atomics: () => { var t = new Int32Array(new SharedArrayBuffer(16)); Atomics.add(t, hN(1), hN(5)); return Atomics.load(t, hN(1)); },
  genNext: () => { function* g() { var x = yield 1; boom(); yield x; } var it = g(); it.next(); return it.next(hS('sent')).value + ''; }, toStringTag: () => Object.prototype.toString.call({ get [Symbol.toStringTag]() { boom(); return 'T'; } }), template: () => `${hS('t')}-${hN(1)}`,
  destructure: () => { var [a, b, ...c] = hIter([1, 2, 3, 4]); return [a, b, c]; }, spreadCall: () => Math.max(...hIter([1, 5, 2])), forOf: () => { var s = 0; for (var x of hIter([1, 2, 3])) { boom(); s += x; } return s; }, classFields: () => { class C { a = (boom(), 1); #b = (boom(), 2); get b() { return this.#b; } } var c = new C(); return c.a + c.b; },
  symbolDesc: () => Symbol(hS('desc')).description, objectToPrimitive: () => +{ [Symbol.toPrimitive](h) { boom(); return 42; } }, instanceofHook: () => ({}) instanceof { [Symbol.hasInstance](v) { boom(); return true; } }, inProxy: () => 'a' in hProxy({ a: 1 }),
  withProxy: () => { var o = hProxy({ q: 3 }); with (o) { return q; } }, deleteProxy: () => delete hProxy({ z: 1 }).z, protoChainProxy: () => { var o = Object.create(hProxy({ inherited: 'yes' })); return o.inherited; }, jsonRawJSON: () => typeof JSON.rawJSON === 'function' ? JSON.rawJSON(hS('12')).rawJSON : 'n/a',
  weakRef: () => { var o = { v: 1 }; var w = new WeakRef(o); boom(); return w.deref().v; }, finalization: () => { var f = new FinalizationRegistry(() => {}); var o = {}; f.register(o, hS('held')); boom(); return f.unregister(o); }, stringIter: () => { var s = ''; for (var c of 'ab' + 'cd') { boom(); s += c; } return s; },
  promiseAll: () => { Promise.all(hIter([1, Promise.resolve(2)])).then((v) => { boom(); sink.push(v.join()); }); return 'queued'; }, asyncFn: () => { (async () => { await null; boom(); sink.push('async'); })(); return 'queued'; },
};
var results = [];
for (var name in cases) {
  var r;
  try { r = show(cases[name]()); } catch (e) { r = 'threw ' + (e && e.constructor && e.constructor.name) + ': ' + (e && e.message); }
  results.push(name + ' = ' + r);
}
Promise.resolve().then(() => { boom(); results.push('jobs = ' + sink.slice(1).join(' ')); log(results.join('\n')); });
