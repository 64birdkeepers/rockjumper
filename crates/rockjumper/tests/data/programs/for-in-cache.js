// The names a `for…in` walks kept per layout, as prototypes gain, lose or hide names and objects
// share layouts.
function names(o) { let s = ""; for (const k in o) s += k + ","; return s; }
function Pt(x, y) { this.x = x; this.y = y; }
Pt.prototype.len = function () { return 0; };
let out = [];
const p = new Pt(1, 2), q = new Pt(3, 4);
for (let i = 0; i < 1000; i++) names(p);
out.push(names(p));
Pt.prototype.extra = 1;
out.push(names(q));
Object.defineProperty(Pt.prototype, "len", { enumerable: false });
out.push(names(p));
Object.prototype[3] = "e";
out.push(names(p));
delete Object.prototype[3];
out.push(names(p));
const r = { a: 1, b: 2, c: 3 };
let seen = "";
for (const k in r) { seen += k; if (k === "a") delete r.b; }
out.push(seen);
const arr = [1, 2]; arr.z = 1;
out.push(names(arr));
out.push(names(Object.create(null)), names("ab"), names(null));
for (let i = 0; i < 5000; i++) { const t = { u: i, v: i }; if (names(t) !== "u,v,") out.push("bad"); }
print(out.join("|"));
