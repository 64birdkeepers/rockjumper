// Arrays the code never makes (`opt::escape`), literals and `new Array(n)` read at constant
// indices, and kinds changed after compiling.
const out = [];
const show = (value) => (typeof value === "number" && !Number.isInteger(value) ? value.toFixed(3) : String(value));
function warm(f, ...rest) { for (let r = 0; r < 20; r++) f(500, ...rest); return f(500, ...rest); }

function smis(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, i + 1, 7]; s += a[1] + a[2] + a.length; } return s; }
function doubles(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [0.5, i * 0.25, 3]; s += a[1] + a[0]; } return s; }
function values(n) { let s = 0; for (let i = 0; i < n; i++) { const a = ["xy", i, null]; s += a[0].length + (a[2] === null ? 1 : 0) + a[1]; } return s; }
out.push(warm(smis), show(warm(doubles)), warm(values));

// An element of any kind, checked to be what the array's kind said, a smi, then a double, a
// string and an object, each a hand-back that builds the array and reads all of it again.
function kinds(n, x) { let s = 0; for (let i = 0; i < n; i++) { const a = [x, i, 2]; s += a[0] * 2 + a[1] + a.length; } return s; }
warm(kinds, 3);
out.push(kinds(10, 1.5), kinds(10, "4"), kinds(10, { valueOf() { return 6; } }), warm(kinds, 5));
// The same inside the loop, the element a call's answer the code knows nothing of.
function answer(i, at) { return arguments.length && i === at ? i + 0.5 : i; }
function called(n, at) { let s = 0; for (let i = 0; i < n; i++) { const v = answer(i, at); const a = [v, 10, i]; s += a[0] * 2 + a[1] + a[2] + a.length; } return s; }
warm(called, -1);
out.push(called(10, 4), warm(called, -1));
function middle(n, x) { let s = 0; for (let i = 0; i < n; i++) { const a = [1, x, i]; s += a[1] - a[2] + a[0]; } return s; }
warm(middle, 2);
out.push(middle(10, 2.25), middle(10, -0), middle(10, "s"));
function wider(n, x) { let s = 0; for (let i = 0; i < n; i++) { const a = [x, 0.5, i]; s += a[0] + a[1] + a[2]; } return s; }
warm(wider, 0.25);
out.push(show(wider(10, 3)), wider(10, "t"), warm(wider, 1.75));

// A hand-back while the array is live, an addition that leaves the integers, then every element.
function overflow(n, k) {
  let s = 0;
  for (let i = 0; i < n; i++) { const a = [i, 2.5, "zz"]; const t = a[0] + k; s += t + a[1] + a[2].length + a.length; }
  return s;
}
warm(overflow, 1);
out.push(overflow(10, 2 ** 31 - 3), warm(overflow, 2));
// In a callee written out in place, whose receiver's layout moves.
const config = { k: 1 };
function inner(v) { return v + config.k; }
function caller(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 20, 300]; s += inner(a[1]) + a[0] + a[2] + a.length; } return s; }
warm(caller);
config.extra = 1;
config.k = 2.5;
out.push(caller(10), warm(caller));

// `new Array(n)` of a constant length, its length and its holes, which the prototype answers for.
function holes(n) { let s = 0; for (let i = 0; i < n; i++) { const a = new Array(16); s += a.length + (a[3] === undefined ? 1 : 0); } return s; }
out.push(warm(holes));
Array.prototype[3] = 5;
out.push(holes(10), warm(holes));
delete Array.prototype[3];
Object.defineProperty(Array.prototype, 3, { get() { return 42; }, configurable: true });
out.push(holes(10));
delete Array.prototype[3];
out.push(holes(10));
function one(n) { let s = 0; for (let i = 0; i < n; i++) { const a = new Array(1); s += a.length; } return s; }
function many(n) { let s = 0; for (let i = 0; i < n; i++) { const a = new Array(65); s += a.length; } return s; }
function none(n) { let s = 0; for (let i = 0; i < n; i++) { const a = new Array(0); s += a.length; } return s; }
out.push(warm(one), warm(many), warm(none));
function gap(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, , 3]; s += a.length + (a[1] === undefined ? 10 : 0) + a[2]; } return s; }
out.push(warm(gap));
Array.prototype[1] = 100;
out.push(gap(10));
delete Array.prototype[1];

// The longest literal taken apart, and the first that is not.
const literal = (length) => new Function("n", `let s = 0; for (let i = 0; i < n; i++) { const a = [i${", 1".repeat(length - 1)}]; s += a[${length - 1}] + a[0] + a.length; } return s;`);
out.push(warm(literal(64)), warm(literal(65)));

// Arrays that escape, are compared, spread, written, or read at an index that is not a constant.
let kept = null;
function escapes(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1]; if (i === n - 1) kept = a; s += a[0]; } return s; }
function compared(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i]; const b = [i]; s += (a === b ? 1 : 0) + a[0]; } return s; }
function sum3(a, b, c) { return a + b + c; }
function spread(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1, 2]; s += sum3(...a); } return s; }
function written(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1]; a[1] = i; s += a[0] + a[1]; } return s; }
function varying(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1, 2]; s += a[i % 3]; } return s; }
function outOfRange(n) { let s = 0; for (let i = 0; i < n; i++) { const a = [i, 1]; s += a[5] === undefined ? 1 : 0; } return s; }
out.push(warm(escapes), kept.join(","), warm(compared), warm(spread), warm(written), warm(varying), warm(outOfRange));

// A rest parameter of a callee written out in place, the caller's arguments, built at a hand-back
// inside the callee, none at all, one handed out, one read in a loop, one whose kind changes.
function restSum(k, ...xs) { const t = xs[0] + k; return t + xs[1] + xs[2].length + xs.length; }
function rests(n, k) { let s = 0; for (let i = 0; i < n; i++) s += restSum(k, i, 2.5, "zz"); return s; }
warm(rests, 1);
out.push(rests(10, 2 ** 31 - 3), warm(rests, 2));
function restCount(...xs) { return xs.length; }
function restNone(n) { let s = 0; for (let i = 0; i < n; i++) s += restCount() + restCount(i) + restCount(i, i, i); return s; }
function restKeep(...xs) { return xs; }
function restKept(n) { let s = 0; for (let i = 0; i < n; i++) s += restKeep(i, 1)[1] + restKeep(i).length; return s; }
function restTotal(...xs) { let s = 0; for (let k = 0; k < xs.length; k++) s += xs[k]; return s; }
function restLoop(n) { let s = 0; for (let i = 0; i < n; i++) s += restTotal(i, 1, 2, 3); return s; }
out.push(warm(restNone), warm(restKept), warm(restLoop));
function restFirst(...xs) { return xs[0] * 2 + xs[1] + xs.length; }
function restKind(n, x) { let s = 0; for (let i = 0; i < n; i++) s += restFirst(x, i); return s; }
warm(restKind, 3);
out.push(restKind(10, 1.5), restKind(10, "4"), warm(restKind, 5));

// Objects in the elements, and an object holding the array, built at a hand-back.
function nested(n, x) {
  let s = 0;
  for (let i = 0; i < n; i++) { const a = [{ v: i }, x, "q" + i]; s += a[0].v + a[1] + a[2].length; }
  return s;
}
warm(nested, 1);
out.push(nested(10, 0.5), warm(nested, 2));

print(out.join(" | "));
