// BigInt operators answered in the chain, binary and compound, comparisons as values and jumps,
// division by nought and mixing with numbers.
var out = [];
var a = 2n ** 70n + 12345n, b = 3n ** 20n, s = 0n, cmp = 0;
for (var i = 0; i < 3000; i++) {
  var x = BigInt(i) * a, y = b + BigInt(i);
  s += (x % y) + (x / y) - (x & y) + (x | 1n) + (x ^ y) + (x << 3n) + (x >> 5n) - x * 2n;
  if (x > y) cmp++; if (x >= y) cmp++; if (x < y) cmp++; if (x <= y) cmp++;
  if (x === y) cmp += 10; if (x !== y) cmp++;
  if (BigInt(i) === BigInt(i)) cmp++;
  var local = 5n; local += x; local -= 3n; local *= 2n; s += local;
}
out.push(s.toString(16).slice(0, 20), cmp, (-7n) % 3n, (-7n) / 2n, 0n === -0n, 1n < 2n, 2n > 1n, 5n >= 5n, 5n <= 4n);
try { 1n / 0n; out.push('no error'); } catch (e) { out.push(e.constructor.name); }
try { 1n % 0n; out.push('no error'); } catch (e) { out.push(e.constructor.name); }
try { 1n + 1; out.push('no error'); } catch (e) { out.push(e.constructor.name); }
out.push(1n < 2, 2 > 1n, 1n == 1, 1n === 1, (2n ** 64n) - 1n);
var bigintOperatorsResult = out.join(" ");
