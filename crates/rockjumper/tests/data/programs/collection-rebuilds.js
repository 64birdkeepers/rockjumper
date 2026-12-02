// Maps and sets rebuilt under their iterators, grown, shrunk, cleared and changed in `forEach`,
// with collections between.
const out = [];
function log(x) { out.push(String(x)); }
let junk = [];
function churn(n) { for (let i = 0; i < n; i++) junk.push({ i, s: "x" + i }); if (junk.length > 20000) junk = []; }

function grows(round) {
  const m = new Map([[0, "a"], [1, "b"]]);
  const it = m.keys();
  const seen = [];
  let r = it.next();
  while (!r.done) {
    seen.push(r.value);
    if (r.value < 40 + round % 7) m.set(r.value + 2, "v" + r.value);
    if (r.value % 5 === 0) churn(50);
    r = it.next();
  }
  return seen.join(",");
}

function shrinks(round) {
  const s = new Set();
  for (let i = 0; i < 200; i++) s.add(i);
  const it = s.values();
  const seen = [];
  for (let k = 0; k < 10; k++) seen.push(it.next().value);
  for (let i = 0; i < 195; i++) if (i % 17 !== round % 17) s.delete(i);
  churn(100);
  for (const v of it) seen.push(v);
  return seen.join(",") + "|" + s.size;
}

function clears(round) {
  const m = new Map();
  for (let i = 0; i < 64; i++) m.set("k" + i, i);
  const it = m.entries();
  const seen = [];
  for (let k = 0; k < 5; k++) seen.push(it.next().value.join(":"));
  m.clear();
  m.set("after" + round, round);
  m.set("again", -1);
  for (const [k, v] of it) seen.push(k + ":" + v);
  const small = new Set([1, 2]);
  const si = small.values();
  si.next();
  small.clear();
  small.add(9);
  seen.push(Array.from(si).join("/"));
  return seen.join(",");
}

function walks(round) {
  const m = new Map();
  for (let i = 0; i < 30; i++) m.set(i, i * i);
  const seen = [];
  m.forEach((v, k, map) => {
    seen.push(k);
    if (k < 10) map.delete(k + 10);
    if (k === 25) for (let i = 100; i < 140; i++) map.set(i, i);
    if (k === 120) map.clear();
    if (k % 8 === 0) churn(30);
  });
  return seen.join(",") + "|" + m.size + "|" + round;
}

function outlives(round) {
  const its = [];
  for (let n = 0; n < 20; n++) {
    const m = new Map();
    for (let i = 0; i < 10 + n; i++) m.set({ id: i }, "n" + n + "i" + i);
    const it = m.values();
    it.next();
    its.push(it);
  }
  churn(5000);
  let sum = 0;
  for (const it of its) for (const v of it) sum += v.length;
  const keys = [];
  for (let i = 0; i < 50; i++) keys.push({ i });
  const w = new WeakMap();
  for (const k of keys) w.set(k, { k });
  churn(3000);
  let hits = 0;
  for (const k of keys) if (w.get(k).k === k) hits++;
  return sum + ":" + hits + ":" + round;
}

function keys(round) {
  const m = new Map();
  m.set(-0, "zero");
  m.set(NaN, "nan");
  const parts = ["al", "pha", "be", "ta"];
  m.set(parts[0] + parts[1], 1);
  m.set(parts[2] + parts[3], 2);
  const s = new Set([0, -0, NaN, NaN, "alpha", "al" + "pha"]);
  return [m.get(0), m.get(NaN), m.get("alpha"), m.get(["be", "ta"].join("")), Object.is([...m.keys()][0], 0), s.size, round % 3].join(",");
}

let total = 0;
for (let round = 0; round < 60; round++) {
  log(grows(round)); log(shrinks(round)); log(clears(round)); log(walks(round)); log(outlives(round)); log(keys(round));
  total += out.length;
}
let hash = 0;
for (const line of out) for (let i = 0; i < line.length; i++) hash = (hash * 31 + line.charCodeAt(i)) | 0;
print(out.slice(0, 6).join("\n"));
print("collection-rebuilds " + total + " " + hash);
