// BigInts through the fused instructions, locals, properties, division, `**`, negation, increments,
// tests and mixed comparisons.
var out = [];
function modPow(base, exponent, modulus) {
  var result = 1n;
  base = base % modulus;
  while (exponent > 0) {
    if (exponent % 2n === 1n) result = result * base % modulus;
    exponent /= 2n;
    base = base ** 2n % modulus;
  }
  return result;
}
function fused(a, b, o) {
  var c = a - b;
  var d = a * b;
  var e = a + b;
  var f = (a + 1n) * o.f;
  var g = a * o.f;
  var h = (b - 3n) - o.f;
  var q = d;
  q /= 7n;
  var i = a;
  var j = i++;
  i--;
  i++;
  var k = -c;
  var l = a ** 3n;
  return [c, d, e, f, g, h, q, i, j, k, l, a & b, a | b, a ^ b, a << 3n, a >> 1n, a % b].join(',');
}
function compare(a, b) {
  var bits = '';
  bits += (a < b) ? 'l' : '-';
  bits += (a <= b) ? 'L' : '-';
  bits += (a > b) ? 'g' : '-';
  bits += (a >= b) ? 'G' : '-';
  bits += (a === b) ? 'e' : '-';
  bits += (a !== b) ? 'n' : '-';
  if (a < b) bits += '1'; else bits += '0';
  if (a > b) bits += '1'; else bits += '0';
  if (a === b) bits += '1'; else bits += '0';
  return bits;
}
function truthy(x) { if (x) return 't'; return 'f'; }
function countDown(n) { var steps = 0; while (n) { n--; steps++; } return steps; }
var o = { f: 5n };
var acc = 0n, text = '';
for (var round = 0; round < 300; round++) {
  acc += modPow(BigInt(round + 2), 65537n, 1000000007n);
  text = fused(BigInt(round) + 10n, 4n, o);
}
out.push(String(acc), text);
var pairs = [[1n, 2n], [2n, 2n], [3n, 2n], [-1n, 0], [5n, 5], [5n, 4], [0n, 0], [2n ** 70n, 1], [-(2n ** 70n), -1], [1, 2n], [2, 1n], [1n, 1.5], [1n, 'x'], [1n, '1'], [1n, 1]];
var bits = [];
for (var round = 0; round < 30; round++) {
  bits = [];
  for (var p = 0; p < pairs.length; p++) bits.push(compare(pairs[p][0], pairs[p][1]));
}
out.push(bits.join(' '));
out.push(truthy(0n) + truthy(1n) + truthy(-1n) + truthy(2n ** 64n), countDown(25n));
function fails(f) { try { return String(f()); } catch (e) { return e.constructor.name; } }
var zero = 0n, one = 1, big = 3n;
out.push(fails(function () { return big / zero; }), fails(function () { var x = big; x /= zero; return x; }), fails(function () { return big + one; }),
  fails(function () { return big * o.g; }), fails(function () { return big ** -1n; }), fails(function () { return big >>> 1n; }), fails(function () { var x = big; return -x; }));
var powers = [], shifts = [];
var bases = [2, -2, 0.5, -0, NaN, Infinity, -8, 10], exponents = [0, 1, 2, 0.5, -1, 1 / 3, NaN, Infinity, 31, 1024];
for (var x = 0; x < bases.length; x++) for (var y = 0; y < exponents.length; y++) powers.push(Object.is(bases[x] ** exponents[y], -0) ? '-0' : String(bases[x] ** exponents[y]));
var words = [-1, 4294967296 + 5, 2147483648, -2147483649, 1.9, -1.9, NaN, Infinity, -Infinity, 3e10];
for (var w = 0; w < words.length; w++) shifts.push(words[w] >>> 0, words[w] >>> 3, 7 >>> words[w]);
out.push(powers.join(','), shifts.join(','));
var bigintFusedResult = out.join(' | ');
