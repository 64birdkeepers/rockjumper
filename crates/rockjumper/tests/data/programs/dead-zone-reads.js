// A `let`, `const` or later parameter used before its declaration in an optimised body, which must
// throw a `ReferenceError`.
function laterParameter(a = x, x) { return a; }
function writeAbove(n) { if (n & 1) { y = n; } let y = 2; return y; }
function readAbove(n) { if (n & 1) { return z; } const z = n; return z; }
function perTurn(n) { var sum = 0; for (var i = 0; i < n; i++) { let t = i * 2; sum += t; } return sum; }
var caught = 0, wrong = 0, sum = 0;
for (var i = 0; i < 20000; i++) {
  try { laterParameter(); wrong++; } catch (e) { if (e instanceof ReferenceError) caught++; else wrong += 100; }
  try { sum += writeAbove(i); if (i & 1) wrong++; } catch (e) { if (e instanceof ReferenceError) caught++; else wrong += 100; }
  try { sum += readAbove(i); if (i & 1) wrong++; } catch (e) { if (e instanceof ReferenceError) caught++; else wrong += 100; }
  sum += perTurn(i & 15);
}
print(caught + " " + wrong + " " + sum);
