// Nodes the second tier takes, element reads, defaults, self names, `typeof`, division, throws into
// callers and more.
function sumRun(xs) { let s = 0; for (let i = 0; i < xs.length; i++) s += xs[i]; return s; }
function readAt(xs, i) { const v = xs[i]; return v === undefined ? -1 : v; }
function withDefault(a, b = 7, c = a + b) { return a * 3 + b + c; }
const countDown = function down(n) { return n <= 0 ? 0 : 1 + down(n - 1); };
function kind(x) { return typeof x; }
function ratio(a, b) { return a / b; }
function risky(n) { if (n % 5 === 3) throw new RangeError("n" + n); return n * 2; }
function guarded(n) { try { return risky(n); } catch (e) { return e instanceof RangeError ? -n : 0; } }
class Base {} class Derived extends Base {}
function isBase(x) { return x instanceof Base; }
const values = [1, 2.5, "s", true, null, undefined, {}, [], () => 1, Symbol("y"), 10n];
let acc = 0;
const ints = [], mixed = [1, 2, 3, 4.5, 5], holey = [1, , 3];
for (let i = 0; i < 64; i++) ints.push(i);
for (let round = 0; round < 4000; round++) {
  acc = (acc + sumRun(ints) + sumRun(mixed) + readAt(holey, round % 4) + readAt(ints, 70)) % 1000003;
  acc = (acc + withDefault(round) + withDefault(round, 1) + withDefault(round, 1, 2)) % 1000003;
  acc = (acc + countDown(round % 20)) % 1000003;
  acc = (acc + kind(values[round % values.length]).length) % 1000003;
  acc = (acc + Math.floor(ratio(round, 7) * 100)) % 1000003;
  acc = (acc + guarded(round)) % 1000003;
  acc = (acc + (isBase(new Derived()) ? 1 : 0) + (isBase(values[round % values.length]) ? 2 : 0)) % 1000003;
}
print(acc);
