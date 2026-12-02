// Optional chains compiled, property, keyed, call, method and delete links, and `??` after them,
// over objects and nullish values.
const values = [{ a: { b: 1, f() { return 3; } }, k: "a" }, { a: null }, {}, null, undefined, { a: { b: 0 } }];
function chain(o) {
  let s = 0;
  s += o?.a?.b ?? 2;
  s += (o?.a?.["b"] ?? 5) * 10;
  s += o?.a?.f?.() ?? 7;
  s += (o?.[o?.k]?.b ?? 4) * 100;
  s += (typeof o?.a === "object" ? 1000 : 0);
  return s;
}
function del(o) { const c = o ? { ...o } : o; return delete c?.a ? 1 : 0; }
let total = 0;
for (let i = 0; i < 300000; i++) total += chain(values[i % values.length]) + del(values[i % values.length]);
print("optional-chains", total);
