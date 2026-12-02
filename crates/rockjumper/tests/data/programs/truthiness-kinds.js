// Truthiness of every kind of value, in compiled code and out.
function t(x) { return x ? 1 : 0; }
function n(x) { if (!x) return "no"; return "yes"; }
const values = [undefined, null, false, true, 0, 1, -1, 0.5, -0, NaN, Infinity, "", "a", {}, [], Symbol("s"), 10n, 0n, function () {}, 2 ** 31, -(2 ** 31)];
let s = 0, text = "";
for (let i = 0; i < 200000; i++) {
  const v = values[i % values.length];
  s = (s * 3 + t(v)) | 0;
  if (i < values.length) text += n(v)[0];
}
print(s + " " + text);
