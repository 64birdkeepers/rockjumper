// Bound functions called in the chain, bound twice, with sloppy, strict, native and class targets,
// ten bound arguments and recursion.
var out = [];
function add(a, b, c) { return (this && this.base || 0) + a + b + (c || 0); }
function sloppyThis() { return typeof this; }
function strictThis() { 'use strict'; return typeof this; }
var b0 = add.bind({ base: 100 }), b1 = add.bind({ base: 10 }, 1), b2 = add.bind(null, 1, 2), nested = b1.bind({ base: 999 }, 2);
var s = 0;
for (var i = 0; i < 3000; i++) s += b0(1, 2) + b1(2) + b2(3) + b2() + nested(4) + nested();
out.push(s, sloppyThis.bind(5)(), strictThis.bind(5)(), sloppyThis.bind(null)(), strictThis.bind(undefined)());
var maxOf = Math.max.bind(null, 7); out.push(maxOf(3, 9), maxOf());
class K { constructor(x) { this.x = x; } } var BK = K.bind(null, 3);
try { BK(); out.push('no error'); } catch (e) { out.push(e.constructor.name); }
out.push(new BK().x, new BK() instanceof K);
var many = function () { return arguments.length + ':' + [].join.call(arguments, ','); }.bind(null, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10);
out.push(many(11, 12));
var thrower = function () { throw new RangeError('b'); }.bind(null);
try { thrower(); } catch (e) { out.push(e.name); }
function rec(n) { return n ? boundRec(n - 1) + 1 : 0; } var boundRec = rec.bind(null); out.push(boundRec(500));
var boundCallsResult = out.join(" ");
