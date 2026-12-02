// A loop whose back edge only the slow path takes, entered by compiled code at the header the edge
// returns to.
function pow2(x, power) {
  const P = 2n ** 127n - 1n;
  let res = x;
  while (power-- > 0n) { res *= res; res %= P; }
  return res;
}
function chain(x) { let v = x; for (let k = 0; k < 6; k++) v = pow2(v, 3000n + BigInt(k)); return v; }
let t = 0n;
for (let i = 0; i < 3; i++) t = (t + chain(BigInt(i + 3))) % 1000000007n;
print(t);
