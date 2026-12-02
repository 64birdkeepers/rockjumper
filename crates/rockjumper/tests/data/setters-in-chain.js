// Setters called from the chain, class and own accessors, missing setters in sloppy and strict
// code, throwing and native ones.
var out = [];
class Box { constructor() { this._v = 0; this.writes = 0; } get v() { return this._v; } set v(x) { this._v = x * 2; this.writes++; return 'ignored'; } }
var box = new Box(), last;
for (var i = 0; i < 300; i++) { box.v = i; last = (box.v = i + 1); }
out.push(box.v, box.writes, last);
function observable(target, key) {
  var value;
  Object.defineProperty(target, key, { get: function () { return value; }, set: function (x) { value = x; target.changes = (target.changes || 0) + 1; }, enumerable: true, configurable: true });
}
var store = {};
observable(store, 'a'); observable(store, 'b');
for (var i = 0; i < 300; i++) { store.a = i; store.b = store.a + 1; }
out.push(store.a, store.b, store.changes);
var readOnly = { get only() { return 7; } };
for (var i = 0; i < 50; i++) readOnly.only = i;
out.push(readOnly.only, (function () { 'use strict'; try { readOnly.only = 1; return 'no error'; } catch (e) { return e.constructor.name; } })());
var thrower = { set x(v) { if (v > 40) throw new RangeError('too big ' + v); this.seen = v; } }, caught = '';
try { for (var i = 0; i < 100; i++) thrower.x = i; } catch (e) { caught = e.message; }
out.push(caught, thrower.seen);
var reshaper = { set grow(v) { this['k' + v] = v; } };
for (var i = 0; i < 30; i++) reshaper.grow = i;
out.push(Object.keys(reshaper).length, reshaper.k29);
var protoTarget = { tag: 'proto' }, plain = {};
for (var i = 0; i < 20; i++) plain.__proto__ = (i % 2 ? protoTarget : Object.prototype);
out.push(Object.getPrototypeOf(plain) === Object.prototype, plain.tag);
var flips = { set f(v) { this.hits = (this.hits || 0) + 1; } };
for (var i = 0; i < 100; i++) { if (i === 50) Object.defineProperty(flips, 'f', { value: 0, writable: true }); flips.f = i; }
out.push(flips.hits, flips.f);
var depth = { set d(n) { this.reached = n; if (n > 0) this.d = n - 1; } };
depth.d = 400;
out.push(depth.reached);
function Fn() {}
Object.defineProperty(Fn, 'label', { set: function (v) { this.labelled = v + '!'; }, configurable: true });
for (var i = 0; i < 20; i++) Fn.label = 'L' + i;
out.push(Fn.labelled);
var list = [];
Object.defineProperty(Array.prototype, 'tail', { set: function (v) { this.push(v); }, configurable: true });
for (var i = 0; i < 10; i++) list.tail = i;
delete Array.prototype.tail;
out.push(list.join(''));
var settersInChainResult = out.join(' ');
