// `try` in compiled code, throwing calls and statements, `finally` both ways, nesting, scopes
// closed by a throw and handler locals.
function risky(i) { if (i % 97 === 0) throw new RangeError("r" + i); return i & 15; }
function body(n) {
  let sum = 0, seen = 0, last = -1;
  for (let i = 0; i < n; i++) {
    let before = i * 3;
    try {
      sum += risky(i);
      if (i % 101 === 0) throw i;
      { let inner = i + 1; const f = () => inner; sum += f() & 1; risky(inner); }
    } catch (e) {
      seen += typeof e === "number" ? 1000 : 1;
      last = before;
    } finally {
      sum ^= 1;
    }
    try { try { risky(i + 3); } finally { sum += 2; } } catch (e) { sum -= 5; }
  }
  return sum + seen + last;
}
function leaves(i) { try { return risky(i); } finally { leaves.count++; } }
leaves.count = 0;
let t = 0, out = 0;
for (let r = 0; r < 40; r++) {
  t += body(2000);
  for (let i = 0; i < 300; i++) { try { t += leaves(i); } catch (e) { out++; } }
}
print(t, out, leaves.count);
