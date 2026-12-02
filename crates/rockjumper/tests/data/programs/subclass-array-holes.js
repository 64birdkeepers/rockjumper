// Holes of arrays of every class filled and read in compiled code, then a prototype holding an
// index every way.
class M extends Array {
  constructor(n) { super(n); for (let i = 0; i < n; i++) if (i % 3) this[i] = i * 2; }
  sum() { let s = 0; for (let i = 0; i < this.length; i++) { const v = this[i]; s += v === undefined ? 1000 : v; } return s; }
}
class N extends M {}
function fill(a) { for (let i = 0; i < a.length; i++) if (a[i] === undefined) a[i] = -i; return a; }
let acc = 0;
function round(tag) {
  let s = 0;
  for (let k = 0; k < 3000; k++) {
    const m = k % 2 ? new M(7) : new N(7);
    s += m.sum();
    s += fill(m).sum();
    const p = new Array(5); p[1] = 1; s += p[0] === undefined ? 3 : p[0];
  }
  acc = (acc * 31 + s) | 0;
  print(tag, s);
}
round("clean");
M.prototype[3] = 77;                                     // an element on a subclass's prototype
round("element");
Object.defineProperty(N.prototype, 6, { get() { return 5; }, set(v) { acc = (acc + 1) | 0; }, configurable: true });
round("setter");
const base = [9, 8, 7, 6, 5, 4, 3, 2];                   // an array with elements made a prototype
const o = Object.create(base); o.length = 8;
let t = 0; for (let i = 0; i < 8; i++) t += o[i]; acc = (acc + t) | 0;
class P extends Array {}
Object.setPrototypeOf(P.prototype, new Proxy(Array.prototype, { get(target, key, receiver) { return typeof key === "string" && key === "2" ? 42 : Reflect.get(target, key, receiver); } }));
const q = new P(4); acc = (acc + (q[2] === 42 ? 1 : 2)) | 0;
const w = Object.create(new String("xyz")); w.length = 3; acc = (acc + (w[1] === "y" ? 5 : 6)) | 0;
round("proxy and wrapper");
print(acc);
