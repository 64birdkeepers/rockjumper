// Calls the second tier inlines in every shape, branches, loops, methods, throws, nested callees
// and hand-backs.
function clamp(x, lo, hi) { if (x < lo) return lo; if (x > hi) return hi; return x; }
function sum(n) { var s = 0; for (var i = 0; i < n; i++) s += clamp(i - 50, 0, 20); return s; }
var t = 0; for (var k = 0; k < 3000; k++) t += sum(100);

function P(x) { this.x = x; }
P.prototype.get = function () { return this.x * 2; };
function twice(p) { return p.get() + p.get(); }
var u = 0; for (var k = 0; k < 30000; k++) u += twice(new P(k));

function boom(v) { if (v > 250) throw new Error("big " + v); return v; }
function safe(v) { try { return boom(v); } catch (e) { return -1; } }
var w = 0; for (var k = 0; k < 3000; k++) w += safe(k % 300);

function sq(a) { return a * a; }
function hyp(a, b) { return sq(a) + sq(b); }
function dist(n) { var d = 0; for (var i = 0; i < n; i++) d += hyp(i, i + 1); return d; }
var v = 0; for (var k = 0; k < 3000; k++) v += dist(20);

function add(a, b) { return a + b; }
function run(n) { var s = 0; for (var i = 0; i < n; i++) s = add(s, i); return s; }
var q = 0; for (var k = 0; k < 3000; k++) q += run(30);
var mixed = add("a", "b") + run(3);

function outer(o) { return o.m(1) + 1; }
function K() {} K.prototype.m = function (a) { return Math.max(a, 2) + this.n; }; K.prototype.n = 5;
var r = 0; for (var k = 0; k < 30000; k++) r += outer(new K());

print("inlining", t, u, w, v, q, mixed, r);
