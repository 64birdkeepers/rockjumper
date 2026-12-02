// A seeded `Math.random`, a captured seed's hash kept to thirty-two bits by `& 0xffffffff`, and
// bets lost once.
var next = (() => {
  let seed = 49734321;
  const random = () => {
    seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffff_ffff;
    seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffff_ffff;
    seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffff_ffff;
    return (seed >>> 0) / 0x1_0000_0000;
  };
  random.set = (value) => { seed = value; };
  return random;
})();
var sums = [];
for (var round = 0; round < 3; round++) {
  var s = 0;
  for (var k = 0; k < 20000; k++) s += next();
  sums.push(s);
  // A seed that is no integer, then one past thirty-two bits, the sum's operand is a double.
  next.set(round == 0 ? 0.75 : 4294967296 * 3 + 5);
}
var truncResult = sums.join(',') + ',' + next();
