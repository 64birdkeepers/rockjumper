// `Math` functions without instructions of their own at sites seeing doubles, ints, NaN, Infinity,
// strings and replacements.
const out = [];
function log(x) { out.push(typeof x === "number" ? x.toFixed(6) : String(x)); }
function trig(a) { return Math.sin(a) * Math.cos(a) + Math.tan(a * 0.1); }
function mixed(a, b) { return Math.pow(a, b) + Math.atan2(a, b) + Math.exp(a * 0.01) - Math.log(b + 2); }
let s = 0;
for (let i = 0; i < 100000; i++) { s += trig(i * 0.001); s += mixed(i & 15, (i >> 4) & 7); }
log(s);
log(trig(3)); log(trig(-0)); log(trig(NaN)); log(trig(Infinity)); log(trig("1.5")); log(mixed("2", "3")); log(mixed(2, "x"));
log(Math.pow(2, 0.5)); log(Math.pow(-8, 1 / 3)); log(Math.pow(0, -1)); log(Math.pow(1, Infinity)); log(Math.pow(-2, 3)); log(Math.pow(2, -1074) > 0);
log(Math.sin(1e300)); log(Math.log(0)); log(Math.log(-1)); log(Math.exp(710)); log(Math.atan2(0, -0)); log(Math.atan2(-0, 0));
log(Math.sqrt(2) + Math.abs(-3) + Math.floor(2.5) + Math.ceil(2.5) + Math.trunc(-2.5) + Math.max(1, 2) + Math.min(1, 2));
// the callee is replaced, the site's guard sends the program's own function its way
const sin = Math.sin; Math.sin = (x) => x * 2; let t = 0;
for (let i = 0; i < 20000; i++) t += trig(i * 0.001); log(t); Math.sin = sin;
for (let i = 0; i < 20000; i++) t += trig(i * 0.001); log(t);
Math.cos = "not a function"; try { trig(1); } catch (e) { log(e.constructor.name); }
print(out.join(" "));
