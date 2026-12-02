// Setters called from compiled code, a class's accessor, one replaced mid-loop, a getter-only
// accessor written in sloppy and strict code, an own data property shadowing it.
class C { constructor() { this._v = 0; } get v() { return this._v; } set v(x) { this._v = x; } }
class D { get only() { return 1; } }
function sloppy(o, n) { let s = 0; for (let i = 0; i < n; i++) { o.v = i; s += o.v; } return s; }
function strictOnly(o) { "use strict"; try { o.only = 5; return 0; } catch (e) { return 1; } }
let total = 0;
const c = new C();
total += sloppy(c, 300000);
Object.defineProperty(C.prototype, "v", { set(x) { this._v = x * 2; }, get() { return this._v; }, configurable: true });
total += sloppy(c, 300000);
const shadow = new C(); Object.defineProperty(shadow, "v", { value: 1, writable: true });
total += sloppy(shadow, 1000);
for (let i = 0; i < 100000; i++) total += strictOnly(new D());
print("setters", total, c._v);
