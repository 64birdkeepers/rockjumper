// BigInt magnitudes in sixty-four-bit limbs at every boundary of products and divisions by an
// invariant limb.
function check(what, got, want) { if (got !== want) throw new Error(what + ": " + got + " != " + want); }
let total = 0n;
const widths = [1n, 63n, 64n, 65n, 127n, 128n, 129n, 255n, 256n, 512n, 1024n];
for (const w of widths) {
  const one = 1n << w;
  for (const d of [1n, 3n, one - 1n, one, one + 1n, (one >> 1n) | 1n]) {
    const q = (one * 7919n + 13n) / d;
    const r = (one * 7919n + 13n) % d;
    check("divmod " + w + " " + d, q * d + r, one * 7919n + 13n);
    if (r < 0n || r >= (d < 0n ? -d : d)) throw new Error("remainder out of range");
    total = (total + q + r) % (1n << 300n);
  }
  // Signs, truncation towards zero, and the remainder taking the dividend's sign.
  for (const a of [one * 7n + 3n, -(one * 7n + 3n)]) for (const b of [one, -one]) {
    check("trunc " + w, a / b * b + (a % b), a);
    check("sign " + w, (a % b) === 0n || ((a % b) < 0n) === (a < 0n), true);
  }
  // Text, both ways, at the radixes that are not a power of the limb width.
  for (const radix of [2, 7, 10, 16, 36]) {
    const text = (one + 12345n).toString(radix);
    check("parse " + w + " " + radix, BigInt(radix === 10 ? text : parseRadix(text, radix)), one + 12345n);
  }
  // The bitwise operators, which go through two's complement a limb at a time.
  total = (total + ((one - 1n) & -one) + ((one | (one - 1n)) ^ one) + ~one) % (1n << 300n);
  // Shifts across a limb boundary in both directions.
  check("shift " + w, ((one << 65n) >> 65n), one);
  check("neg shift " + w, ((-one << 65n) >> 65n), -one);
  // Doubles, which round once.
  if (w <= 52n) check("f64 " + w, Number(one), 2 ** Number(w));
  check("asIntN " + w, BigInt.asUintN(64, one * 3n + 5n), 5n % (1n << 64n) === 5n ? (one * 3n + 5n) & ((1n << 64n) - 1n) : 0n);
}
function parseRadix(text, radix) { let v = 0n, b = BigInt(radix); for (const c of text) v = v * b + BigInt(parseInt(c, radix)); return v.toString(); }
// A modular exponentiation, which is where every one of these meets at once.
function powmod(b, e, m) { let r = 1n; b %= m; while (e > 0n) { if (e & 1n) r = r * b % m; b = b * b % m; e >>= 1n; } return r; }
const p = (1n << 521n) - 1n;
for (let i = 1n; i < 40n; i++) total = (total + powmod(i * 7n + 1n, p - 2n, p)) % (1n << 300n);
print("big-integers " + total);
