// Spread in calls, constructs and literals over arrays, holes, strings, sets, maps, generators and
// non-iterables.

const out = [];
function log(x) { out.push(typeof x === "object" && x !== null ? JSON.stringify(x) : String(x)); }
function sum(...xs) { let s = 0; for (const x of xs) s += x; return s; }
function args3(a, b, c) { return [a, b, c, arguments.length]; }
class P { constructor(x, y, z) { this.v = [x, y, z]; } }
function* gen() { yield 1; yield 2; yield 3; }
const seen = [];
class Tracked extends Array { [Symbol.iterator]() { seen.push("iter"); return super[Symbol.iterator](); } }
function run(round) {
  const a = [1, 2, 3, 4];
  const h = [1, , 3];
  log(sum(...a)); log(sum(...a, ...a)); log(sum(0, ...a, 5)); log(sum(...h)); log(sum());
  log(args3(...a)); log(args3(...h)); log(args3(1, ...[])); log(args3(...[1], ...[2, 3, 4, 5]));
  log(Math.max(...a)); log(Math.min(...a, -1)); log(String.fromCharCode(...[72, 105]));
  log([...a, ...h, ...a]); log([0, ...a]); log([...a, 9]); log([...[]]); log([..."héllo"]); log([...new Set([3, 3, 4])]); log([...gen()]); log([...new Map([[1, 2]])]);
  log(new P(...a).v); log(new P(...[7]).v); log(new P(...[]).v);
  const t = Tracked.from([5, 6]); log(sum(...t)); log([...t]);
  log(a.push(...h)); log(a);
  const nested = [[1, 2], [3]]; log([].concat(...nested)); log(Math.max(...nested.map((r) => Math.max(...r))));
  try { sum(...5); } catch (e) { log(e.constructor.name); }
  try { sum(...null); } catch (e) { log(e.constructor.name); }
  try { [...{}]; } catch (e) { log(e.constructor.name); }
  const o = { f(...xs) { return this.k + xs.length; }, k: round };
  log(o.f(...a)); log(o.f(...a, ...a));
  const big = new Array(300).fill(round); log(sum(...big)); log([...big].length);
  const dbl = [0.5, 1.5, 2.5]; log(sum(...dbl)); log([...dbl, ...a]);
  return out.length;
}
let total = 0;
for (let round = 0; round < 60; round++) total += run(round);
print(out.join("\n")); print("spread " + total + " " + seen.length);
