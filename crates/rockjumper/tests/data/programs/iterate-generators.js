// `for…of` over generators without building `{value, done}`, plain, delegating, closed early and
// throwing.
function* inner(n) { for (let i = 0; i < n; i++) yield i; return -1; }
function* outer(n) { yield 100; const got = yield* inner(n); yield 200 + got; }
function* thrower() { yield 1; throw new Error("boom"); }
let total = 0, log = [];
for (let r = 0; r < 2000; r++) { for (const v of outer(4)) total += v; for (const v of inner(20)) total += v; }
for (const v of outer(4)) total += v;
for (const v of outer(0)) total += v;
let seen = 0;
for (const v of inner(10)) { seen++; if (v === 3) break; total += v; }
try { for (const v of thrower()) total += v; } catch (e) { log.push(e.message); }
// A generator whose `return` is watched, so an early `break` proves the close still happens.
function* watched() { try { yield 1; yield 2; yield 3; } finally { log.push("closed"); } }
for (const v of watched()) { total += v; break; }
// Not a generator, an ordinary iterable, and a generator with its own `next`.
const plain = { [Symbol.iterator]() { let i = 0; return { next: () => (i < 3 ? { value: i++, done: false } : { value: 9, done: true }) }; } };
for (const v of plain) total += v;
const g = inner(5);
g.next = function () { return { value: 42, done: this.calls++ > 2 }; };
g.calls = 0;
for (const v of g) total += v;
// Spread and destructuring take the same step.
const spread = [...inner(5)];
const [a, b] = inner(9);
total += spread.length + a + b;
// A generator whose result object is kept, it must still be a real object with both properties.
const kept = inner(3).next();
log.push(typeof kept === "object" && kept.value === 0 && kept.done === false ? "object" : "wrong");
print("iterate-generators " + total + " " + seen + " " + log.join(","));
