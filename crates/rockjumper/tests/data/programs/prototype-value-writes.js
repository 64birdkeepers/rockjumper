// A prototype's data properties given new values every way while instances read them in compiled
// code.
class A { m() { return 1; } }
A.prototype.flag = 0;
class V { constructor(x) { V.prototype.isV = true; this.x = x; } }
const a = new A();
function keyed(o, k, v) { o[k] = v; }
function read(o) { return o.flag + o.m(); }
let acc = 0;
for (let i = 0; i < 20000; i++) {
  A.prototype.flag = i & 7;
  if (i % 5 === 0) keyed(A.prototype, "flag", -(i & 3));
  if (i % 997 === 0) A.prototype.m = function () { return i & 15; };
  if (i % 1999 === 0) Object.defineProperty(A.prototype, "flag", { value: 3, writable: true, enumerable: true, configurable: true });
  acc = (acc + read(a)) | 0;
  const v = new V(i);
  if (v.isV) acc = (acc + (v.x & 3)) | 0;
}
Object.defineProperty(A.prototype, "ro", { value: 5, writable: false });
let threw = 0;
for (let i = 0; i < 1000; i++) {
  try { (function () { "use strict"; a.ro = 5; })(); } catch (e) { if (e instanceof TypeError) threw++; }
}
print(acc, threw);
