// Inlined calls of several bodies behind a body test, callees replaced, fresh closures, and facts
// kept across calls and merges.
function A(v) { this.v = v; this.w = 1; }
A.prototype.get = function () { return this.v; };
A.prototype.bump = function () { this.v = this.v + 1; return this.v; };
function B(v) { this.v = v; }
B.prototype.get = function () { return this.v * 2; };
function C(v) { this.x = v; this.v = v; }
C.prototype.get = function () { return -this.v; };
function D(v) { this.v = v; }
D.prototype.get = function () { return 7; };
function sum(xs, n) { let s = 0; for (let i = 0; i < n; i++) s += xs[i % xs.length].get(); return s; }
function twice(o, n) { let s = 0; for (let i = 0; i < n; i++) { s += o.v; s += o.bump(); s += o.v; } return s; }
function merge(o, n) { let s = 0; for (let i = 0; i < n; i++) { let t = (i & 1) ? o.get() : o.v; s += t + o.v; } return s; }
function maker(k) { return function (x) { return x + k; }; }
function each(f, n) { let s = 0; for (let i = 0; i < n; i++) s += f(i); return s; }
function top(x) { return x * 3; }
function callTop(n) { let s = 0; for (let i = 0; i < n; i++) s += top(i); return s; }
let total = 0;
total += sum([new A(1), new B(2)], 200000);
total += sum([new A(1), new B(2), new C(3)], 200000);
total += sum([new A(1), new B(2), new C(3), new D(4)], 200000);
total += twice(new A(5), 200000) % 1000003;
total += merge(new A(3), 200000);
for (let k = 0; k < 6; k++) total += each(maker(k), 50000);
total += callTop(200000);
top = function (x) { return x - 1; };
total += callTop(200000);
A.prototype.get = function () { return this.w; };
total += sum([new A(1), new B(2)], 200000);
print("inline-callees", total);
