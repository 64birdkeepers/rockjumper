// `Math` built-ins over integers answering integers, `max`, `min` and rounding at the boundaries.
function mx(a, b) { return Math.max(a, b); }
function mn(a, b) { return Math.min(a, b); }
function fl(a) { return Math.floor(a); }
function ce(a) { return Math.ceil(a); }
function tr(a) { return Math.trunc(a); }
function ab(a) { return Math.abs(a); }
const ints = [0, 1, -1, 7, -7, 2147483647, -2147483648, 1073741824, -1073741824];
// The same sites, given doubles once they have learned integers, the guard has to send them the
// long way rather than truncate.
const after = [0.5, -0.5, 1.5, -1.5, 2147483648, -2147483649, NaN, Infinity, -Infinity, -0];
let total = 0;
const out = [];
for (let r = 0; r < 3000; r++) {
  for (const a of ints) {
    total = (total + fl(a) + ce(a) + tr(a) + ab(a)) | 0;
    for (const b of ints) total = (total + mx(a, b) + mn(a, b)) | 0;
  }
}
for (const a of after) out.push(fl(a), ce(a), tr(a), ab(a), mx(a, 1), mn(a, 1));
// The magnitude of the most negative integer is one past the top of the integers, so the site
// that has only ever seen integers has to answer this one with a double.
out.push(ab(-2147483648), ab(2147483647), ab(-2147483647), ab(0), ab(-0));
// `Math.max()` of no arguments and of three, neither is the two-argument form.
out.push(Math.max(), Math.min(), Math.max(1, 2, 3), Math.min(3, 2, 1));
// A constant on either side, which the body stages itself.
function left(x) { return Math.max(100, x); }
function right(x) { return Math.min(x, 100); }
for (let r = 0; r < 2000; r++) for (const a of ints) total = (total + left(a) + right(a)) | 0;
print("integer-math " + total + " " + out.join(",").replace(/-0(?=,|$)/g, "-0"));
