// `super.m` with a constant home (`Builder::super_constant`), methods replaced, deleted and found
// further up.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 20; r++) f(500, ...rest); return f(500, ...rest); }

class A { m() { return 1; } n() { return 100; } get g() { return this.k * 2; } static s() { return 7; } }
class B extends A { m() { return super.m() + 10; } }
class C extends B { m() { return super.m() + 1000; } n() { return super.n() + 1; } get g() { return super.g + 1; } static s() { return super.s() * 3; } }
const c = new C();
c.k = 4;
function calls(n) { let s = 0; for (let i = 0; i < n; i++) s += c.m() + c.n() + c.g + C.s(); return s; }
out.push(warm(calls));

// The method replaced on the base, then on a prototype further up, then deleted.
B.prototype.m = function () { return 20 + A.prototype.m.call(this); };
out.push(calls(10));
A.prototype.n = function () { return 200; };
out.push(calls(10), warm(calls));
B.prototype.n = function () { return 300; };
out.push(calls(10));
delete B.prototype.n;
out.push(calls(10));
A.prototype.m = function () { return 2; };
out.push(calls(10), warm(calls));

// A getter's `this`, and a static method replaced.
c.k = 1.5;
out.push(calls(10));
A.s = function () { return 9; };
out.push(calls(10));

// The home given another prototype, then none.
class Other { m() { return 5000; } n() { return 6000; } }
Object.setPrototypeOf(C.prototype, Other.prototype);
out.push(calls(10));
Object.setPrototypeOf(C.prototype, B.prototype);
out.push(warm(calls));
function bare(n) { let s = 0; for (let i = 0; i < n; i++) s += c.n(); return s; }
warm(bare);
Object.setPrototypeOf(C.prototype, null);
try { bare(1); } catch (error) { out.push(error.constructor.name); }
Object.setPrototypeOf(C.prototype, B.prototype);
out.push(bare(10));

// A name the base gains that it did not have, between it and where the name was found.
class P { t() { return 1; } }
class Q extends P {}
class R extends Q { t() { return super.t() * 10; } }
const r = new R();
function tees(n) { let s = 0; for (let i = 0; i < n; i++) s += r.t(); return s; }
out.push(warm(tees));
Q.prototype.t = function () { return 3; };
out.push(tees(10));
Object.defineProperty(Q.prototype, "t", { get() { return () => 4; }, configurable: true });
out.push(tees(10));
delete Q.prototype.t;
out.push(tees(10), warm(tees));

// An object literal's method, its home is no prototype.
const base = { m() { return 11; } };
const literal = { __proto__: base, m() { return super.m() + 1; } };
function literals(n) { let s = 0; for (let i = 0; i < n; i++) s += literal.m(); return s; }
out.push(warm(literals));
base.m = function () { return 21; };
out.push(literals(10));
Object.setPrototypeOf(literal, { m() { return 31; } });
out.push(literals(10));

// A name found nowhere.
class Missing extends A { m() { return super.absent(); } }
const missing = new Missing();
function absent(n) { let s = 0; for (let i = 0; i < n; i++) { try { s += missing.m(); } catch (error) { s += error instanceof TypeError ? 1 : 0; } } return s; }
out.push(warm(absent));
A.prototype.absent = function () { return 50; };
out.push(absent(10));

print(out.join(" | "));
