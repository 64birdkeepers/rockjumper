// `f.apply(t, list)` and `Reflect.apply` of a constant array, every length and kind, changed after
// compiling, holey and typed.
const out = [];
const show = (value) => (typeof value === "number" && !Number.isInteger(value) ? value.toFixed(3) : String(value));

function sum3(a, b, c) { return a + b + c; }
function count() { let s = arguments.length * 1000; for (let k = 0; k < arguments.length; k++) s += arguments[k]; return s; }
function sloppyThis(a) { return (this === globalThis ? "global" : typeof this) + a; }
function strictThis(a) { "use strict"; return String(this) + a; }

const smis = [1, 2, 3, 4];
const doubles = [0.5, 1.25, -2.75];
const values = ["a", "b", "c"];
const empty = [];
const single = [7];
const wide32 = Array.from({ length: 32 }, (_, k) => k);
const wide33 = Array.from({ length: 33 }, (_, k) => k);
const grows = [1, 2, 3];
const shrinks = [1, 2, 3, 4];
const widens = [1, 2, 3];
const holey = [1, , 3];
const typed = new Int32Array([4, 5, 6]);
const written = [10, 20, 30];

function viaApply(n) { let s = 0; for (let i = 0; i < n; i++) s += sum3.apply(null, smis); return s; }
function viaReflect(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(sum3, null, smis); return s; }
function viaDoubles(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(sum3, null, doubles); return s; }
function viaValues(n) { let s = ""; for (let i = 0; i < n; i++) s = sum3.apply(null, values); return s; }
function viaEmpty(n) { let s = 0; for (let i = 0; i < n; i++) s += count.apply(null, empty); return s; }
function viaSingle(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(count, null, single); return s; }
function via32(n) { let s = 0; for (let i = 0; i < n; i++) s += count.apply(null, wide32); return s; }
function via33(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(count, null, wide33); return s; }
function viaGrows(n) { let s = 0; for (let i = 0; i < n; i++) s += count.apply(null, grows); return s; }
function viaShrinks(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(count, null, shrinks); return s; }
function viaWidens(n) { let s = 0; for (let i = 0; i < n; i++) s += count.apply(null, widens); return s; }
function viaHoley(n) { let s = 0; for (let i = 0; i < n; i++) s += count.apply(null, holey); return s; }
function viaTyped(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(count, null, typed); return s; }
function viaWritten(n) { let s = 0; for (let i = 0; i < n; i++) s += sum3.apply(null, written); return s; }
function viaSloppy(n) { let s = ""; for (let i = 0; i < n; i++) s = sloppyThis.apply(null, single) + Reflect.apply(sloppyThis, 5, single); return s; }
function viaStrict(n) { let s = ""; for (let i = 0; i < n; i++) s = strictThis.apply(null, single) + Reflect.apply(strictThis, 5, single); return s; }

function warm(f) { for (let r = 0; r < 20; r++) f(500); return f(500); }

out.push(warm(viaApply), warm(viaReflect), show(warm(viaDoubles)), warm(viaValues), warm(viaEmpty), warm(viaSingle));
out.push(warm(via32), warm(via33));
warm(viaGrows); grows.push(4); out.push(viaGrows(10));
warm(viaShrinks); shrinks.length = 2; out.push(viaShrinks(10));
warm(viaWidens); widens[1] = 2.5; out.push(show(viaWidens(10)));
Array.prototype[1] = 100;
out.push(warm(viaHoley));
delete Array.prototype[1];
out.push(viaHoley(10), warm(viaTyped));
warm(viaWritten); written[2] = 1000; out.push(viaWritten(10));
out.push(warm(viaSloppy), warm(viaStrict));

// A target that writes and then overflows, the hand-back resumes inside it.
const counter = { n: 0 };
const big = [2 ** 31 - 2, 1];
function adds(a, b) { counter.n++; return a + b + 1; }
function viaAdds(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(adds, null, big); return s; }
out.push(warm(viaAdds), counter.n);

// `Reflect.apply` replaced, and a target that is no function.
function viaReplaced(n) { let s = 0; for (let i = 0; i < n; i++) s += Reflect.apply(sum3, null, smis); return s; }
warm(viaReplaced);
const original = Reflect.apply;
Reflect.apply = (f, t, list) => -1;
out.push(viaReplaced(10));
Reflect.apply = original;
const notCallable = { apply: Function.prototype.apply };
function viaNotCallable(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    try { s += Reflect.apply(i < n - 1 ? sum3 : notCallable, null, smis); } catch (error) { s += error instanceof TypeError ? 1000 : -1; }
  }
  return s;
}
out.push(warm(viaNotCallable));
function viaApplyNotCallable(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    try { s += (i < n - 1 ? sum3 : notCallable).apply(null, smis); } catch (error) { s += error instanceof TypeError ? 1000 : -1; }
  }
  return s;
}
out.push(warm(viaApplyNotCallable));

print(out.join(" | "));
