// Polymorphic stores, `key in object` and `f.call(t, …)` answered by the chain, and the cases that
// still take the long way.
var out = [];

// Stores at a site of eight layouts.
function put(o, v) { o.x = v; }
function putKeep(o, v) { return (o.x = v); }
var layouts = [];
for (var k = 0; k < 8; k++) { var o = {}; o['f' + k] = k; o.x = 0; layouts.push(o); }
for (var r = 0; r < 3000; r++) put(layouts[r & 7], r);
out.push(layouts.map(function (o) { return o.x; }).join(','));
var kept = 0;
for (var r = 0; r < 3000; r++) kept += putKeep(layouts[r & 7], r & 1);
out.push(kept);
// The field widens, integers, then doubles, then objects, then a string.
for (var r = 0; r < 800; r++) put(layouts[r & 7], r < 200 ? r : r < 400 ? r + 0.5 : r < 600 ? { r: r } : 's' + r);
out.push(typeof layouts[0].x + ':' + layouts[7].x);
// A frozen one and a non-extensible one among them, a setter up one's chain.
var frozen = Object.freeze({ f9: 1, x: 'frozen' });
var sealed = Object.preventExtensions({ f10: 1, x: 'sealed' });
var seen = [];
var proto = { set x(v) { seen.push(v); } };
var setterHeir = Object.create(proto); setterHeir.f11 = 1;
var mixed = layouts.concat([frozen, sealed, setterHeir]);
for (var r = 0; r < 1100; r++) put(mixed[r % 11], 'v' + r);
out.push(frozen.x + ',' + sealed.x + ',' + seen.length + ',' + Object.prototype.hasOwnProperty.call(setterHeir, 'x'));
// Additions to fresh objects of many layouts, then a prototype that gains a setter for the name.
function add(o) { o.y = 1; return o; }
var adds = 0;
for (var r = 0; r < 2000; r++) { var o = {}; o['g' + (r & 7)] = r; adds += add(o).y; }
var adder = { set y(v) { seen.push('y' + v); } };
var heirs = 0;
for (var r = 0; r < 200; r++) { var o = Object.create(adder); o['h' + (r & 7)] = r; add(o); if (!Object.prototype.hasOwnProperty.call(o, 'y')) heirs++; }
out.push(adds + ':' + heirs + ':' + seen.length);

// `in`, read from the table where it knows.
function has(k, o) { return k in o; }
var parent = { inherited: 1 };
var objects = [];
for (var k = 0; k < 6; k++) { var o = Object.create(parent); o['own' + k] = k; objects.push(o); }
var hits = 0;
for (var r = 0; r < 3000; r++) {
  var o = objects[r % 6];
  hits += (has('own' + (r % 6), o) ? 1 : 0) + (has('inherited', o) ? 10 : 0) + (has('missing', o) ? 100 : 0);
}
out.push(hits);
parent.missing = 1;
out.push(has('missing', objects[0]));
delete parent.missing;
out.push(has('missing', objects[0]) + ',' + has('toString', objects[1]));
var acc = {}; Object.defineProperty(acc, 'got', { get: function () { return 1; } });
var trapped = new Proxy({}, { has: function (t, k) { return k === 'yes'; } });
var ta = new Uint8Array(2); Uint8Array.prototype['1.5'] = 1;
out.push([has('got', acc), has('yes', trapped), has('no', trapped), has('1.5', ta), has('1', ta), has('length', [1, 2]), has(Symbol.iterator, [])].join(','));
delete Uint8Array.prototype['1.5'];
try { has('x', 'a string'); out.push('no error'); } catch (e) { out.push(e instanceof TypeError ? 'type error' : 'wrong'); }

// `f.call(t, …)`.
function sum3(a, b, c) { return (this && this.base || 0) + a + (b | 0) + (c | 0) + arguments.length; }
var target = { base: 100 };
var calls = 0;
for (var r = 0; r < 3000; r++) calls += sum3.call(target, 1, 2, 3) + sum3.call(target, r & 1) + sum3.call(null, 1, 1);
out.push(calls);
function who() { return this === undefined ? 'undefined' : typeof this; }
function whoStrict() { 'use strict'; return this === undefined ? 'undefined' : typeof this; }
out.push([who.call(), whoStrict.call(), who.call(5), whoStrict.call(5), who.call.call(who, 'x'), sum3.call.call(sum3, target, 1, 2, 3)].join(','));
class K { constructor() { this.k = 1; } }
try { K.call({}); out.push('class called'); } catch (e) { out.push(e instanceof TypeError ? 'class refused' : 'wrong'); }
var bound = sum3.bind({ base: 7 }, 1);
var proxied = new Proxy(sum3, { apply: function (t, self, args) { return 'proxy:' + args.length; } });
out.push([bound.call(target, 2, 3), proxied.call(target, 1, 2), Math.max.call(null, 3, 9, 4)].join(','));
try { Function.prototype.call.call(42); out.push('called a number'); } catch (e) { out.push(e instanceof TypeError ? 'not callable' : 'wrong'); }

var chainStoresInCallResult = out.join(' ');
