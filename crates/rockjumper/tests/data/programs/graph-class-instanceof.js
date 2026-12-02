// `instanceof` and `new` against classes whose `prototype` lies in a spilled slot, and prototypes
// changed mid-loop.
class A {} class B extends A {} class C2 extends B { constructor() { super(); this.k = 1; } }
function F() {} function G() {} G.prototype = Object.create(F.prototype);
function count(xs, K, n) { let s = 0; for (let i = 0; i < n; i++) if (xs[i % xs.length] instanceof K) s++; return s; }
function make(K, n) { let s = 0; for (let i = 0; i < n; i++) { const o = new K(); s += o instanceof A ? 1 : 0; } return s; }
let total = 0;
const xs = [new A(), new B(), new C2(), new G(), {}, []];
total += count(xs, A, 300000) + count(xs, B, 300000) + count(xs, C2, 300000) + count(xs, F, 300000);
total += make(A, 100000) + make(B, 100000) + make(C2, 100000);
Object.setPrototypeOf(B.prototype, Object.prototype);
total += count(xs, A, 300000) + make(B, 100000);
F.prototype = {};
total += count(xs, F, 300000);
print("class-instanceof", total);
