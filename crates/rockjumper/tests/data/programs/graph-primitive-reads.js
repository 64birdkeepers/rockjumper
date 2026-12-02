// Property reads on primitives from the shared table, absences, prototype methods, keyed reads and
// absences outlived.
function probe(xs, n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const v = xs[i % xs.length];
    if (v.isColor) s += 1;
    if (v.isVector3) s += 2;
    if (typeof v.toString === "function") s += 3;
  }
  return s;
}
function keyed(o, n) { let s = 0; for (let i = 0; i < n; i++) for (const k in o) { const v = o[k]; s += (typeof v === "number") ? v : 1; } return s; }
const values = [1, 2.5, "s", true, false, Symbol("q"), 10n, { isColor: true }, { isVector3: 1, a: 2 }, [1]];
let total = probe(values, 300000);
total += keyed({ a: 1, b: 2, c: "x" }, 100000) + keyed({ b: 1, a: 3 }, 100000);
Number.prototype.isColor = true;
total += probe(values, 100000);
Boolean.prototype.isVector3 = 7;
String.prototype.isColor = 0;
total += probe(values, 100000);
delete Number.prototype.isColor;
total += probe(values, 100000);
Object.prototype.isVector3 = 1;
total += probe(values, 100000);
print("primitive-reads", total);
