// Rest parameters and spread calls compiled, from the machine's arguments and inlined callees, and
// spreads that throw.
function rest(a, ...more) { return a + more.length * 10 + (more[0] | 0); }
function sum(...xs) { let s = 0; for (const x of xs) s += x; return s; }
class Base { finish(node, type, extra) { return node + type.length + (extra | 0); } }
class Derived extends Base { finish(...args) { const r = super.finish(...args); return r + 1; } }
function thrower(...xs) { if (xs.length > 2) throw new Error("many"); return xs.length; }
let parts = [0, 0, 0, 0, 0];
const d = new Derived();
for (let i = 0; i < 200000; i++) {
  parts[0] += rest(i, 1, 2, 3) + rest(i) + rest(i, 5);
  parts[1] += sum(...[i, 1, 2]) + sum(i) + sum();
  parts[2] += d.finish(i, "Identifier") + d.finish(i, "X", 3);
  parts[3] += Math.max(...[i, 7, 3]);
  try { parts[4] += thrower(...(i % 1000 === 0 ? [1, 2, 3] : [1])); } catch (e) { parts[4] += 100; }
}
function* gen() { yield 1; yield 2; }
parts.push(sum(...gen()), sum(..."12".split("").map(Number)));
print("rest-spread", parts.join(" "));
