// `>>>`, a word read as unsigned, as a number past 2^31 and as bits a bitwise reader takes back,
// counts the machine masks, doubles cut to thirty-two bits, and `x >>> 0` of a negative number.
function hash(seed) {
  seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffffffff;
  seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffffffff;
  seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffffffff;
  return seed;
}
function wide(x, n) { return (x >>> n) + 0.5; }
function big(x) { var u = x >>> 0; return u > 2147483647 ? u - 4294967296 * 0.5 : u; }
var t = 0, s = 49734321;
for (var i = 0; i < 20000; i++) {
  s = hash(s);
  t += wide(s, i & 63) + big(s) + big(-i) + (1.5e10 * i >>> (i & 7)) + ((s >>> 0) % 1000);
}
t += wide(3.7, 1) + big(undefined | 0) + (-1 >>> 0) + (-1 >>> 32) + (-1 >>> 31);
print(t);
