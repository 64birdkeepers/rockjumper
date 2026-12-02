// A register taken from a phi at its block's entry, where the split lands at the piece's own start.
var phiEvictionResult = (function () {
  const show = (value) => (Object.is(value, -0) ? "-0" : String(value));
  function run(p, s, xs) {
    let t = -0, u = -0;
    for (let r = 0; r < 3; r++) {
      const d = p.x * s * (r + 1);
      const e = r === 1 ? p.z : p.y;
      for (let i = 0; i < xs.length; i++) {
        t += xs[i] * d;
        if (xs[i] > 2) u += xs[i] * e;
        if (typeof e === "number" && e === e) t -= e * 0.5;
      }
    }
    return [t, u];
  }
  const xs = [0.5, 1.5, 2.5, 3.5, -1.25, 4];
  const zs = [-0, -1, -0];
  const out = [];
  // Warmed by calls whose inner loop is one turn, so that the body is compiled for a call and not
  // entered part-way through the inner loop, whose values would then come in through phis.
  let sum = 0;
  for (let n = 0; n < 5000; n++) sum += run({ x: n & 3, y: 0.5, z: 1 }, 2, [3])[1];
  out.push(sum);
  sum = 0;
  for (let n = 0; n < 20000; n++) {
    const [t, u] = run({ x: 1.5 + (n & 7), y: 0.25 * (n & 3), z: n & 5 }, 2, xs);
    sum += t + u;
  }
  out.push(sum.toFixed(4));
  const cases = [
    { x: 3, y: 7, z: 0.5 },
    { x: -0, y: -0, z: -0 },
    { x: NaN, y: NaN, z: 1 },
    { x: 1.5, y: "4", z: 2.25 },
    { x: 2.5, y: undefined, z: -3 },
    { x: 2 ** 31, y: { valueOf() { return 3; } }, z: 7 },
    { x: 0.1, y: 2 ** 40, z: "x" },
  ];
  for (const one of cases) {
    const [t, u] = run(one, -1, xs);
    const [z, w] = run(one, 0, zs);
    out.push(show(t) + "/" + show(u) + "/" + show(z) + "/" + show(w));
  }
  sum = 0;
  for (let n = 0; n < 20000; n++) {
    const one = cases[n % cases.length];
    const [t, u] = run({ x: one.x, y: n & 1 ? one.y : n, z: n & 2 ? one.z : 0.5 }, 0.5, xs);
    sum += (t === t ? t : 1) + (u === u ? u : 2);
  }
  out.push(sum.toFixed(4));
  var text = out.join(" ");
  var wanted =
    "30000 13355000.0000 -237/145/-21.75/-0 0/-0/0/-0 NaN/NaN/NaN/-0 -103.5/102.5/-3.375/-0 " +
    "-152.25/NaN/4.5/-0 -138512695317/130/-10.5/-0 -6597069766662.45/NaN/-3298534883328/-0 " +
    "6478277146771813.0000";
  return text === wanted ? "phi eviction ok" : "phi eviction wrong: " + text;
})();
