// `for…of` over maps and sets stepped by the table while `next` is the realm's, and every case that
// must take the protocol's way.
const out = [];
function log(x) { out.push(String(x)); }

function walk(m, s, round) {
  let acc = 0;
  for (const [k, v] of m) { acc += k * 3 + v; if (k === 5 && round % 2) m.delete(7); if (k === 9) m.set(100 + round, 1); }
  for (const k of m.keys()) acc += k;
  for (const v of m.values()) acc ^= v;
  for (const x of s) { acc += x; if (x === 2) s.add(50); }
  for (const [a, b] of s.entries()) acc += a - b + 1;
  for (const x of s) { if (x > 3) break; acc += 1; }
  acc += [...m.keys()].length + Array.from(s).length + [...s].reduce((p, q) => p + q, 0);
  return acc;
}

let total = 0;
for (let round = 0; round < 400; round++) {
  const m = new Map(); for (let i = 0; i < 20; i++) m.set(i, i * i);
  const s = new Set([1, 2, 3, 4, 5]);
  total += walk(m, s, round);
}
log(total);

const MapIter = Object.getPrototypeOf(new Map().entries());
const saved = MapIter.next;
MapIter.next = function () { const r = saved.call(this); if (!r.done) r.value = [r.value[0], -1]; return r; };
log(walk(new Map([[1, 1], [2, 2]]), new Set([7]), 1));
MapIter.next = saved;
log(walk(new Map([[1, 1], [2, 2]]), new Set([7]), 1));

const savedIterator = Set.prototype[Symbol.iterator];
Set.prototype[Symbol.iterator] = function* () { yield 42; };
log(walk(new Map([[3, 3]]), new Set([1, 2]), 2));
Set.prototype[Symbol.iterator] = savedIterator;

const SetIter = Object.getPrototypeOf(new Set().values());
let threw = 0;
try { SetIter.next.call(new Map().keys()); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
try { MapIter.next.call(new Set().values()); } catch (e) { threw += e instanceof TypeError ? 1 : 100; }
log(threw);

const cleared = new Map([[1, "a"], [2, "b"], [3, "c"]]);
const seen = [];
for (const [k, v] of cleared) { seen.push(k + v); if (k === 1) { cleared.clear(); cleared.set(9, "z"); } }
log(seen.join(","));

let hash = 0;
for (const line of out) for (let i = 0; i < line.length; i++) hash = (hash * 31 + line.charCodeAt(i)) | 0;
print(out.join("\n"));
print("collection-steps " + out.length + " " + hash);
