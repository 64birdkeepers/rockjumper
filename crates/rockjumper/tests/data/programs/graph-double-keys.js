// Element reads and writes whose key is a double, Math.floor of a product, a fraction, -0, NaN,
// and an integer arithmetic operand that is -0.
(function () {
  const deck = [];
  for (let i = 0; i < 52; i++) deck.push(i);
  let seed = 7;
  function random() { seed = (seed * 16807) % 2147483647; return (seed - 1) / 2147483646; }
  let sum = 0;
  for (let round = 0; round < 20000; round++) {
    for (let i = deck.length - 1; i > 0; i--) {
      const j = Math.floor(random() * (i + 1));
      const t = deck[i]; deck[i] = deck[j]; deck[j] = t;
    }
    sum += deck[0] * 3 + deck[51];
  }
  print("shuffle", sum);
  const a = [10, 20, 30];
  let odd = 0;
  for (let k = 0; k < 300000; k++) {
    const key = k === 299990 ? 1.5 : k === 299991 ? -0 : k === 299992 ? NaN : Math.floor((k % 3) * 1.0000001);
    const v = a[key];
    odd += v === undefined ? 1000 : v;
  }
  print("keys", odd);
  let z = 0;
  for (let k = 0; k < 200000; k++) {
    const m = k === 199999 ? -0 : Math.floor(k % 5);
    const p = m * 5;
    z += 1 / (p + (k === 199999 ? 0 : 1));
  }
  print("minus zero", z);
})();
