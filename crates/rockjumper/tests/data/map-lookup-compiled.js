// `Map.get`, `Map.has` and `Set.has` asked of the table in compiled code, hits, misses, -0,
// deleted, double, string and NaN keys.
function get(m, k) { return m.get(k); }
function has(m, k) { return m.has(k); }
function shas(s, k) { return s.has(k); }
const out = [];
for (let round = 0; round < 400; round++) {
  const m = new Map(), s = new Set();
  const objs = [{}, {a: 1}, [], function () {}];
  for (let i = 0; i < 50; i++) m.set(i * 7, "v" + i);
  m.set(-0, "zero"); m.set(1.5, "onehalf"); m.set("k", "str"); m.set(objs[1], "obj1"); m.set(NaN, "nan");
  m.delete(14); m.delete(objs[0]);
  for (const o of objs) s.add(o);
  for (let i = 0; i < 20; i++) s.add(i);
  s.delete(3);
  let sig = "";
  for (let i = -2; i < 360; i += 1) sig += (get(m, i) || "-") + (has(m, i) ? "1" : "0");
  sig += get(m, 0) + get(m, -0) + get(m, 1.5) + get(m, "k") + get(m, objs[1]) + get(m, objs[0]) + get(m, NaN) + has(m, 14) + has(m, 21);
  for (const o of objs) sig += shas(s, o);
  for (let i = 0; i < 22; i++) sig += shas(s, i) ? "y" : "n";
  sig += get(new Map(), 1) + has(new Map(), objs[2]) + shas(new Set(), 5);
  if (round === 0 || round === 399) out.push(sig.length + ":" + sig.slice(0, 80) + "|" + sig.slice(-60));
}
var mapLookupResult = out.join(" / ");
