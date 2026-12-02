var log = typeof print === 'function' ? print : console.log;
var sink = [];
function churn() { var a = []; for (var i = 0; i < 1500; i++) a.push({ i: i, s: 'y' + i, t: [i] }); sink[0] = a; sink[0] = null; }
function boom() { gc(); churn(); }
function el(s) { return { toString() { boom(); return s + 'q'.repeat(3); }, toLocaleString() { boom(); return 'L' + s; } }; }
function show(v) { try { if (v && typeof v === 'object') { if (Array.isArray(v)) return '[' + v.map(show).join(',') + ']'; return '{' + Object.keys(v).map(k => k + ':' + show(v[k])).join(',') + '}'; } return String(v); } catch (e) { return '<' + e.constructor.name + '>'; } }
var cases = {
  joinMany: () => [el('a'), el('b'), el('c'), 'plain' + 1, el('d')].join('|'),
  toLocale: () => [el('a'), 1.5, el('b')].toLocaleString(),
  sortDefault: () => [el('c'), el('a'), el('b'), 'b0'].sort().map(String).join(),
  sortStringsKept: () => { var a = []; for (var i = 0; i < 20; i++) a.push('s' + (19 - i) + 'x'.repeat(i)); a.sort((x, y) => { boom(); return x < y ? -1 : x > y ? 1 : 0; }); return a[0] + a[19]; },
  concatSpreadable: () => [1].concat({ length: 2, 0: 'a', 1: 'b', get [Symbol.isConcatSpreadable]() { boom(); return true; } }, [el('z')].map(String)),
  stringifyNested: () => JSON.stringify([[el('x')], { k: [1, { toJSON() { boom(); return 'tj' + 'q'.repeat(5); } }] }, 'tail' + 2], (k, v) => (typeof v === 'object' && v && 'toString' in v && !Array.isArray(v) && v.toString !== Object.prototype.toString) ? String(v) : v),
  stringifyKeysGetters: () => JSON.stringify({ get a() { boom(); return 'A' + 1; }, get b() { boom(); return ['B' + 2]; }, c: 'C' }),
  mapForEachDelete: () => { var m = new Map([['a', 1], ['b', 2], ['c', 3], ['d', 4]]); var seen = []; m.forEach((v, k) => { boom(); seen.push(k); if (k === 'a') { m.delete('b'); m.set('e' + 5, 5); } }); return seen.join(); },
  setIterDelete: () => { var s = new Set(['p', 'q', 'r', 's']); var seen = []; for (var v of s) { boom(); seen.push(v); if (v === 'p') { s.delete('q'); s.add('t' + 1); } } return seen.join(); },
  thenGetter: () => { var t = { get then() { boom(); return (res) => { boom(); res('thenable' + 1); }; } }; Promise.resolve(t).then(v => { boom(); sink.push(v); }); return 'queued'; },
  errorToString: () => Error.prototype.toString.call({ get name() { boom(); return 'N' + 1; }, get message() { boom(); return 'M' + 2; } }),
  tagged: () => { function tag(strs, ...vals) { boom(); return strs.raw.join('/') + vals.join(); } return tag`a${'x' + 1}b${el('y')}c`; },
  replaceFnObj: () => 'a-b-c'.replace(/-/g, () => el('R')),
  replaceDollar: () => 'abc'.replace(/(b)/, { toString() { boom(); return '[$1$&]'; } }),
  splitSymbol: () => 'a.b'.split({ [Symbol.split](s, lim) { boom(); return s.split('.').map(x => x + x); } }).join(),
  matchFlags: () => { var r = /a/g; Object.defineProperty(r, 'flags', { get() { boom(); return 'g'; } }); return 'aa'.replaceAll(r, 'b'); },
  objectEntriesDelete: () => { var o = { get a() { boom(); delete o.b; return 1; }, b: 2, c: 'c' + 3 }; return Object.entries(o).map(e => e.join(':')).join(); },
  definePropsMany: () => { var d = {}; for (var i = 0; i < 10; i++) (function (i) { Object.defineProperty(d, 'k' + i, { get() { boom(); return { value: 'v' + i, enumerable: true }; }, enumerable: true }); })(i); return Object.keys(Object.defineProperties({}, d)).length; },
  arrayFromSetMap: () => Array.from(new Set(['x', 'y']), (v) => { boom(); return v + v; }).join(),
  flatDeepStrings: () => [['a' + 1, ['b' + 2, [el('c')]]]].flat(Infinity).map(String).join(),
  structuredKeysSort: () => Object.keys({ b: 1, a: 2, 10: 3, 2: 4, [Symbol.iterator]: 5 }).join(),
  argumentsObject: () => { function f() { boom(); var a = arguments; boom(); return Array.prototype.join.call(a, '+'); } return f('x' + 1, el('y'), 3); },
  closureChain: () => { function mk(n) { var s = 'c' + n; return () => { boom(); return s; }; } var fs = []; for (var i = 0; i < 20; i++) fs.push(mk(i)); return fs.map(f => f()).join('').length; },
  generatorState: () => { function* g() { var a = 'g' + 1; yield a; boom(); var b = [a, 'h' + 2]; yield b.join(); } return [...g()].join('|'); },
  asyncState: () => { (async () => { var x = 'as' + 1; await null; boom(); var y = { x }; await null; boom(); sink.push(y.x + y.x); })(); return 'queued'; },
  stringBuilder: () => { var s = ''; for (var i = 0; i < 50; i++) { s += 'p' + i; if (i % 10 === 0) boom(); } return s.length; },
  ropeFlatten: () => { var s = 'a'; for (var i = 0; i < 30; i++) s = s + ('b' + i) + s.slice(0, 3); boom(); return s.charCodeAt(s.length - 1) + ':' + s.length; },
  regexCaptures: () => { var m = /(a+)(b*)(c?)/.exec('x' + 'aaabbc'); boom(); return m.join('/') + m.index; },
  numberToStrings: () => { var a = []; for (var i = 0; i < 30; i++) a.push((i * 1.1).toString(36)); boom(); return a.join('').length; },
  symbolKeys: () => { var o = {}; for (var i = 0; i < 10; i++) o[Symbol('s' + i)] = i; boom(); return Object.getOwnPropertySymbols(o).map(s => s.description).join(); },
  weakMapChurn: () => { var w = new WeakMap(), keep = []; for (var i = 0; i < 100; i++) { var k = {}; if (i % 10 === 0) keep.push(k); w.set(k, 'v' + i); } boom(); boom(); return keep.map(k => w.get(k)).join(); },
  protoSwap: () => { var o = { own: 1 }; Object.setPrototypeOf(o, { get inherited() { boom(); Object.setPrototypeOf(o, { inherited: 'second' + 2 }); return 'first' + 1; } }); return o.inherited + o.inherited; },
  dictionaryDelete: () => { var o = {}; for (var i = 0; i < 200; i++) o['k' + i] = i; for (var i = 0; i < 200; i += 2) delete o['k' + i]; boom(); o['fresh' + 1] = 1; delete o['fresh1']; boom(); boom(); return Object.keys(o).length + ':' + o.k199; },
};
var results = [];
for (var name in cases) { var r; try { r = show(cases[name]()); } catch (e) { r = 'threw ' + (e && e.constructor && e.constructor.name) + ': ' + (e && e.message); } results.push(name + ' = ' + r); }
Promise.resolve().then(() => null).then(() => null).then(() => { boom(); results.push('jobs = ' + sink.slice(1).join(' ')); log(results.join('\n')); });
