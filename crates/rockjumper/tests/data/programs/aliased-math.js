// A built-in reached by another name, a local, an argument or a capture, guessed by the site and
// compared before use.
const floor = Math.floor, ceil = Math.ceil, trunc = Math.trunc, abs = Math.abs, sqrt = Math.sqrt;
const sin = Math.sin, cos = Math.cos, log = Math.log, atan = Math.atan;
const max = Math.max, min = Math.min, pow = Math.pow, imul = Math.imul;
const m = Math;
function kinds(n) {
  let h = 0;
  for (let i = 0; i < n; i++) {
    const x = i * 1.5 - 30;
    h += floor(x) + ceil(x) + trunc(x) + abs(x) + sqrt(abs(x));
    h += Math.round(sin(x) * 1000 + cos(x) * 1000 + log(abs(x) + 1) * 1000 + atan(x) * 1000);
    h += max(x, 7) + min(x, 7) + pow(i % 5, 2) + imul(i, 31);
    h += m.floor(x) + m.max(x, 3);
    h |= 0;
  }
  return h;
}
// A name that is rebound after the site has learned the built-in, the guess is wrong from then on
// and the comparison has to take the ordinary call.
let swap = Math.floor;
function through(n) { let h = 0; for (let i = 0; i < n; i++) h = (h + swap(i * 1.5)) | 0; return h; }
// A built-in handed in as an argument, and a local that shadows one.
function apply(f, n) { let h = 0; for (let i = 0; i < n; i++) h = (h + f(i * 1.25)) | 0; return h; }
function shadowed(n) { const abs = (x) => x + 1; let h = 0; for (let i = 0; i < n; i++) h = (h + abs(i)) | 0; return h; }
let total = 0;
for (let r = 0; r < 400; r++) {
  total = (total + kinds(50)) | 0;
  total = (total + through(50) + apply(Math.ceil, 50) + apply(floor, 50) + shadowed(50)) | 0;
  if (r === 200) swap = (x) => x * 2;
}
// The kinds again with the values where the answer is not obvious.
const odd = [NaN, Infinity, -Infinity, -0, 0, 2 ** 53, -(2 ** 53), 1e-320, 2147483648];
const out = [];
for (const x of odd) out.push(floor(x), ceil(x), trunc(x), abs(x), sqrt(x), max(x, 1), min(x, 1), pow(x, 2), imul(x, 3));
print("aliased-math " + total + " " + out.join(",").slice(0, 120));
