// Remainders of doubles, an LCG whose product outgrows 32 bits, signs, zero, infinities, NaN.
(function () {
  let seed = 49734321, sum = 0;
  for (let i = 0; i < 2000000; i++) {
    seed = (seed * 16807) % 2147483647;
    sum += seed & 1023;
  }
  print("lcg", seed, sum);
  const xs = [5.5, -5.5, 0, -0, Infinity, -Infinity, NaN, 1e300, 7];
  const ys = [2, -2, 0, -0, Infinity, NaN, 0.3, 1e-300, 3];
  let out = [];
  for (let r = 0; r < 20000; r++) {
    for (const x of xs) for (const y of ys) {
      const m = x * 1.5 % y;
      if (r === 19999) out.push(Object.is(m, -0) ? "-0" : String(m));
    }
  }
  print(out.join(" "));
})();
