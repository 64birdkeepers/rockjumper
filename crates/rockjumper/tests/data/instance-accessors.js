// Accessors defined per instance, as observable libraries make them, read at polymorphic sites,
// replaced, setter-only and beside data properties.
var out = [];
function Obs(i) { this.n = i; this['k' + i] = i; }
var objs = [];
for (var i = 0; i < 12; i++) {
  var x = new Obs(i);
  if (i % 4 === 3) x.v = 100;
  else Object.defineProperty(x, 'v', { get: function () { return this.n; }, set: function (v) { this.n = v; }, configurable: true });
  Object.defineProperty(x, 'only', { set: function (v) { this.n = v; }, configurable: true });
  Object.defineProperty(x, 'm', { get: function () { var self = this; return function () { return self.n * 2; }; }, configurable: true });
  objs.push(x);
}
Obs.prototype.twice = function () { return this.v * 2; };
var tot = 0, undef = 0;
for (var r = 0; r < 3000; r++) {
  var x = objs[r % 12];
  tot += x.v + x.twice() + x.m();
  if (x.only === undefined) undef++;
  if (r === 1500) Object.defineProperty(objs[0], 'v', { get: function () { return -1; }, configurable: true });
}
out.push(tot, undef);
var instanceAccessorsResult = out.join(' ');
