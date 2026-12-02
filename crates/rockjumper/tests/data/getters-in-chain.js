// Getters called in the chain for calls and reads, at polymorphic sites, after constants, throwing,
// bound and native.
var out = [];
function Thing(n) { this.n = n; }
Object.defineProperty(Thing.prototype, 'method', { get: function () { var self = this; return function (k) { return self.n * k + (this === self ? 1 : 0); }; } });
Object.defineProperty(Thing.prototype, 'size', { get: function () { return this.n + 1; } });
var own = { n: 3 }; Object.defineProperty(own, 'go', { get: function () { return function () { return this.n + 100; }; } });
var bound = { n: 5 }; Object.defineProperty(bound, 'go', { get: function () { return function () { return this.n; }; }.bind(null) });
var thrower = {}; Object.defineProperty(thrower, 'go', { get: function () { throw new RangeError('getter'); } });
var counted = { hits: 0 }; Object.defineProperty(counted, 'fn', { get: function () { this.hits++; return () => this.hits; } });
class Base { get act() { return () => 'base:' + this.tag; } }
class Derived extends Base { constructor() { super(); this.tag = 'd'; } call() { return super.act(); } self() { return this.act(); } }
var shapes = [];
for (var i = 0; i < 14; i++) { var t = new Thing(i); t['extra' + i] = i; shapes.push(t); }
var owners = [];
for (var i = 0; i < 12; i++) { var o = { n: i }; o['k' + i] = 1; Object.defineProperty(o, 'g', { get: function () { return this.n * 2; } }); owners.push(o); }
var s = 0;
for (var r = 0; r < 3000; r++) {
  var t = shapes[r % 14], w = owners[r % 12];
  s += t.method(2) + own.go() + counted.fn() + t.size + w.g + (1 + t.size) + (2 + w.g);
  var local = own; s += local.go();
}
var d = new Derived();
out.push(s, counted.hits, d.call(), d.self(), new Thing(4).method(3));
try { bound.go(); out.push('bound ok'); } catch (e) { out.push(e.constructor.name); }
try { thrower.go(); out.push('no error'); } catch (e) { out.push(e.name + ':' + e.message); }
var natives = { get m() { return Math.max; } };
out.push(natives.m(3, 9));
var gettersInChainResult = out.join(' ');
