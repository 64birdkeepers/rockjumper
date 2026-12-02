// `toFixed`, `toPrecision`, `toExponential` and `toString(radix)` over a grid of values and every
// count of places.
const hash = (text, seed) => { let h = seed >>> 0; for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619) >>> 0; return h; };
const values = [0, -0, 0.5, 1.5, 2.5, -2.5, 0.05, 0.005, 0.0005, 1.005, 8.345, 10.235, 4.35, 1e-7, 1e-21, 5e-324, 2.2250738585072014e-308, 1e21 - 1e5, 1e21, 123456789012345680000, 0.000001, 0.1 + 0.2, 1 / 3, 2 / 3, 9.5, 99.5, 999.5, 9.99, 99.99, 999.999, 0.96, 0.996, 0.9996, 9.7182, 19.5, 1.45, 1.55, -9.7, -0.001, -0.0004, 4294967296.5, 9007199254740993, 4503599627370496.5, Number.MAX_SAFE_INTEGER, Number.EPSILON, Number.MAX_VALUE];
for (let i = 1; i < 300; i++) values.push(i / 7, -i / 11, i * 0.05, i / 3, i * 1.005, i * 0.1, 10 ** (i % 25) / 3, 1 / (i + 1), i * 0.995, i ** 3 / 8, (i * 977 + 13) / 100, 2 ** (i % 60) + 0.5, 999.5 + i * 0.001, 9.995 + i * 0.0001);
const out = [];
const grid = (name, from, to, format) => {
  for (let d = from; d <= to; d++) {
    let h = 2166136261, count = 0;
    for (const v of values) {
      let text;
      try { text = format(v, d); } catch (e) { text = e.constructor.name; }
      h = hash(text, h); count++;
    }
    out.push(name + " " + d + " " + count + " " + h.toString(16));
  }
};
grid("toFixed", 0, 100, (v, d) => v.toFixed(d));
grid("toPrecision", 1, 100, (v, d) => v.toPrecision(d));
grid("toExponential", 0, 100, (v, d) => v.toExponential(d));
grid("toString", 2, 36, (v, d) => v.toString(d));
grid("toStringInt", 2, 36, (v, d) => Math.trunc(v * 1000).toString(d));
for (const text of ["toFixed", "toPrecision", "toExponential"]) for (const bad of [-1, 101, 1000, NaN, Infinity, "x"]) {
  try { out.push(text + " " + String(bad) + " " + (5.5)[text](bad)); } catch (e) { out.push(text + " " + String(bad) + " " + e.constructor.name); }
}
out.push([(9.7182).toFixed(0), (99.5).toFixed(0), (999.999).toFixed(2), (9.9999).toFixed(3), (0.9999).toFixed(2), (-9.7).toFixed(0), (1.005).toFixed(2), (2.5).toFixed(0), (-2.5).toFixed(0), (0.5).toFixed(0), (1e21).toFixed(2), (-0).toFixed(2), (-0.0001).toFixed(2), (NaN).toFixed(1), (Infinity).toFixed(1), (123.456).toFixed(), (0).toFixed(5), (5e-324).toFixed(100).length, (1.45).toFixed(1), (8.345).toFixed(2)].join(" "));
out.push([(123.456).toPrecision(4), (0.000123).toPrecision(2), (123456).toPrecision(2), (1e21).toPrecision(3), (99.99).toPrecision(3), (0).toPrecision(5), (-1.5).toPrecision(1), (1.25).toPrecision(2), (1.35).toPrecision(2)].join(" "));
out.push([(255).toString(16), (255).toString(2), (-255).toString(36), (0.5).toString(2), (0.1).toString(3), (1e21).toString(7), (3.14159).toString(16), (2 ** 53).toString(2), (-0).toString(2), (NaN).toString(5), (Infinity).toString(5)].join(" "));
print(out.join("\n"));
