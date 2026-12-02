// `f(...list)` of a constant array (`Builder::spread_constant`), every length and kind, changed
// after compiling.
const out = [];
const show = (value) => (typeof value === "number" && !Number.isInteger(value) ? value.toFixed(3) : String(value));
function warm(f) { for (let r = 0; r < 20; r++) f(500); return f(500); }

function sum3(a, b, c) { return a + b + c; }
function sum5(a, b, c, d, e) { return a + b * 2 + c * 3 + d * 4 + e * 5; }
function count() { let s = arguments.length * 1000; for (let k = 0; k < arguments.length; k++) s += arguments[k]; return s; }
function joined(...xs) { return xs.join("/"); }

const smis = [1, 2, 3, 4];
const doubles = [0.5, 1.25, -2.75];
const values = ["a", "b", "c"];
const empty = [];
const pair = [10, 20];
const wide32 = Array.from({ length: 32 }, (_, k) => k);
const wide33 = Array.from({ length: 33 }, (_, k) => k);
const grows = [1, 2, 3];
const shrinks = [1, 2, 3, 4];
const widens = [1, 2, 3];
const holey = [1, , 3];
const typed = new Int32Array([4, 5, 6]);
const text = "xyz";
const set = new Set([7, 8, 9]);
const own = [1, 2, 3];
const swapped = [1, 2, 3];
const stepped = [1, 2, 3];

function viaSmis(n) { let s = 0; for (let i = 0; i < n; i++) s += sum3(...smis); return s; }
function viaDoubles(n) { let s = 0; for (let i = 0; i < n; i++) s += sum3(...doubles); return s; }
function viaValues(n) { let s = ""; for (let i = 0; i < n; i++) s = sum3(...values); return s; }
function viaAround(n) { let s = 0; for (let i = 0; i < n; i++) s += sum5(i, ...pair, 3, ...empty, 4); return s; }
function viaTwo(n) { let s = 0; for (let i = 0; i < n; i++) s += sum5(...pair, ...smis); return s; }
function viaEmpty(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...empty); return s; }
function via32(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...wide32); return s; }
function via33(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...wide33); return s; }
function viaRest(n) { let s = ""; for (let i = 0; i < n; i++) s = joined(i, ...values, ...pair); return s; }
out.push(warm(viaSmis), show(warm(viaDoubles)), warm(viaValues), warm(viaAround), warm(viaTwo), warm(viaEmpty), warm(via32), warm(via33), warm(viaRest));

function viaGrows(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...grows); return s; }
function viaShrinks(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...shrinks); return s; }
function viaWidens(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...widens); return s; }
warm(viaGrows); grows.push(4); out.push(viaGrows(10));
warm(viaShrinks); shrinks.length = 2; out.push(viaShrinks(10));
warm(viaWidens); widens[1] = 2.5; out.push(show(viaWidens(10)));

function viaHoley(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...holey); return s; }
function viaTyped(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...typed); return s; }
function viaText(n) { let s = ""; for (let i = 0; i < n; i++) s = joined(...text); return s; }
function viaSet(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...set); return s; }
function viaFresh(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1, 2]; s += sum3(...a); } return s; }
function viaParameter(n, list) { let s = 0; for (let i = 0; i < n; i++) s += sum3(...list); return s; }
out.push(warm(viaHoley), warm(viaTyped), warm(viaText), warm(viaSet), warm(viaFresh));
for (let r = 0; r < 20; r++) viaParameter(500, smis);
out.push(viaParameter(10, values), viaParameter(10, [1, 2]));
Array.prototype[1] = 100;
out.push(viaHoley(10));
delete Array.prototype[1];

// An iterator of the array's own, and the realm's replaced and put back.
function viaOwn(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...own); return s; }
warm(viaOwn);
own[Symbol.iterator] = function* () { yield 9; yield 8; };
out.push(viaOwn(10));
function viaSwapped(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...swapped); return s; }
warm(viaSwapped);
const values0 = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 5; };
out.push(viaSwapped(10));
Array.prototype[Symbol.iterator] = values0;
out.push(viaSwapped(10));
function viaStepped(n) { let s = 0; for (let i = 0; i < n; i++) s += count(...stepped); return s; }
warm(viaStepped);
const iteratorPrototype = Object.getPrototypeOf([][Symbol.iterator]());
const next0 = iteratorPrototype.next;
let steps = 0;
iteratorPrototype.next = function () { return steps++ < 2 ? { value: 50, done: false } : ((steps = 0), { value: undefined, done: true }); };
out.push(viaStepped(10));
iteratorPrototype.next = next0;
out.push(viaStepped(10));

// A callee that leaves its compiled code with operands beneath it, inside another call, its sum
// leaves the integers only once the code is compiled.
const big = [2 ** 30, 5];
const config = { bump: 0 };
let calls = 0;
function adds(a, b) { calls++; return a + b + config.bump; }
function outer(x, y) { return x * 2 + y; }
function viaAdds(n) { let s = 0; for (let i = 0; i < n; i++) s = (s + adds(...big)) % 1000003; return s; }
function viaNested(n) { let s = 0; for (let i = 0; i < n; i++) s = (s + outer(1, adds(...big)) - outer(...pair)) % 1000003; return s; }
warm(viaAdds);
warm(viaNested);
config.bump = 2 ** 30;
out.push(viaAdds(10), viaNested(10), calls);

// A rest handed on whole from a callee written out in place, into one that is written out in it
// too and leaves its code two callees deep, and a rest read again after it is spread.
const forward = { bump: 0 };
function leaf(a, b, c) { return a + b + c + forward.bump; }
function handsOn(...xs) { return leaf(...xs) % 1000003; }
function readsAgain(...xs) { return (leaf(...xs) % 1000003) + xs.length + xs[2]; }
function viaForward(n) { let s = 0; for (let i = 0; i < n; i++) s = (s + handsOn(i, 2 ** 29, 3) + readsAgain(i, 7, 2 ** 29)) % 1000003; return s; }
warm(viaForward);
forward.bump = 2 ** 30 + 2 ** 29;
out.push(viaForward(10), warm(viaForward));

// A method, a callee that changes, and one that is no function.
const box = { k: 3, m(a, b) { return this.k * (a + b); } };
function viaMethod(n) { let s = 0; for (let i = 0; i < n; i++) s += box.m(...pair); return s; }
out.push(warm(viaMethod));
let target = sum3;
function viaTarget(n) { let s = 0; for (let i = 0; i < n; i++) s += target(...smis); return s; }
warm(viaTarget);
target = (a, b) => a * b;
out.push(viaTarget(10));
target = { notAFunction: true };
try { viaTarget(1); } catch (error) { out.push(error.constructor.name); }

print(out.join(" | "));
