// Keyed writes by name from the shared table, additions, overwrites, setters, frozen objects and
// index-like strings.
function clone(src) { const dst = {}; for (const u in src) { dst[u] = {}; for (const p in src[u]) dst[u][p] = src[u][p]; } return dst; }
function over(o, keys, n) { let s = 0; for (let i = 0; i < n; i++) { const k = keys[i % keys.length]; o[k] = i; s += o[k]; } return s; }
const parts = [];
let total = 0;
const src = { a: { x: 1, y: 2 }, b: { x: 3, z: 4 }, c: { w: 5 } };
for (let i = 0; i < 50000; i++) { const d = clone(src); total += d.a.x + d.b.z + d.c.w; }
parts.push(total);
parts.push(over({ p: 0, q: 0 }, ["p", "q", "r"], 200000));
let calls = 0;
class S { set k(v) { calls += v; } }
parts.push(String(over(new S(), ["k"], 1000)), calls);
const f = Object.freeze({ p: 1 });
parts.push(over(f, ["p"], 1000));
const arr = [];
parts.push(over(arr, ["0", "1", "2"], 3000), arr.length);
const proto = {};
const kid = Object.create(proto);
parts.push(over(kid, ["m"], 10000));
Object.defineProperty(proto, "m", { set(v) { calls += 1; }, get() { return 7; } });
parts.push(over(kid, ["m"], 10000), calls);
print("keyed-writes", parts.join(" "));
