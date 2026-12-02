// An object whose fields two ways into a join write differently, kept as phis and made only where
// something looks at it.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};

// A slot one arm writes, `r.x` after the `if` is a phi of the two.
function oneArm(c, a) { const r = { x: 1, y: 2 }; if (c) r.x = a; return r.x * 10 + r.y; }
function bothArms(c, a, b) { const r = { x: 1, y: 2 }; if (c) r.x = a; else r.x = b; return r.x + r.y; }
function threeWays(k, a) { const r = { x: 0, y: 0 }; switch (k) { case 0: r.x = a; break; case 1: r.y = a; break; default: r.x = a; r.y = a; } return r.x * 3 + r.y; }
function nested(c, d, a) { const r = { x: 1, y: 2 }; if (c) { if (d) r.x = a; else r.y = a; } else { r.y = r.x; } return r.x * 5 + r.y; }
function inLoop(n, a) { const r = { s: 0, last: -1 }; for (let i = 0; i < n; i++) { if (i & 1) r.s += a; else r.last = i; } return r.s * 100 + r.last; }
function leaves(c, a) { const r = { x: 1, y: 2 }; if (c) r.x = a; const q = r.x + r.y; return q; }
for (let i = 0; i < 3000; i++) {
  mix(oneArm(i & 1, i));
  mix(bothArms(i & 1, i, i * 2));
  mix(threeWays(i % 3, i));
  mix(nested(i & 1, i & 2, i));
  mix(inLoop(5 + (i & 3), i));
  mix(leaves(i & 1, i));
}
// What the fields hold changes after the code was made.
for (const a of [0.5, "s", null, undefined, { v: 1 }, -0, 2 ** 40, NaN, true]) {
  for (const c of [0, 1]) {
    mix(oneArm(c, a));
    mix(bothArms(c, a, a));
    mix(threeWays(c, a));
    mix(nested(c, 1 - c, a));
    mix(inLoop(4, a));
    mix(leaves(c, a));
  }
}

// A check that fails after the join builds the object it was the fields of.
function escapesAfter(c, a, sink) { const r = { x: 1, y: 2 }; if (c) r.x = a; else r.y = a; if (sink) sink.push(r); return r.x + r.y; }
function readsAfterCall(c, a, f) { const r = { x: 1, y: 2 }; if (c) r.x = a; else r.y = a; f(); return r.x * 2 + r.y; }
function keepsTwo(c, a) { const p = { v: 1 }, q = { v: 2 }; if (c) p.v = a; else q.v = a; return p.v * 10 + q.v; }
const kept = [];
for (let i = 0; i < 2000; i++) {
  mix(escapesAfter(i & 1, i, null));
  mix(readsAfterCall(i & 1, i, () => {}));
  mix(keepsTwo(i & 1, i));
}
for (let i = 0; i < 6; i++) {
  mix(escapesAfter(i & 1, i + 0.5, kept));
  mix(escapesAfter(i & 1, "k" + i, kept));
}
mix(kept.length);
mix(JSON.stringify(kept).length);
mix(readsAfterCall(1, 2, () => { kept.length = 0; }));
mix(keepsTwo(1, "w"));
mix(keepsTwo(0, 0.25));

// The destructuring of a pair, an array iterator whose array and index are written in one arm
// of each step.
function pairSum(p) { const [a, b] = p; return a + b; }
function pairHead(p) { const [a, , c] = p; return a * 3 + c; }
function pairDefault(p) { const [a = 10, b = 20] = p; return a + b; }
function pairRest(p) { const [a, ...r] = p; return a + r.length; }
function swap(a, b) { [a, b] = [b, a]; return a * 10 + b; }
function fresh(i) { const [x, y] = [i, i + 1]; return x * y; }
function entries(m) { let s = 0; for (const [k, v] of m) s += k * v; return s; }
const pairs = [[1, 2], [3, 4], [5, 6, 7], [8], [], [9, undefined], [undefined, 1]];
for (let i = 0; i < 4000; i++) {
  const p = pairs[i % pairs.length];
  mix(pairSum([i, i + 1]));
  mix(pairHead([i, 1, i + 2]));
  mix(pairDefault(p));
  mix(pairRest(p));
  mix(swap(i, i + 1));
  mix(fresh(i));
}
for (let i = 0; i < 40; i++) {
  mix(pairSum(["a", "b"]));
  mix(pairSum([1.5, 2.5]));
  mix(pairHead([{ valueOf() { return 1; } }, 2, 3]));
  mix(pairSum("xy"));
  mix(pairSum(new Set([1, 2])));
  mix(pairSum({ [Symbol.iterator]() { let n = 0; return { next() { return { done: n > 1, value: n++ + 5 }; } }; } }));
}
const map = new Map(); for (let i = 0; i < 20; i++) map.set(i, i * 2);
const arrayOfPairs = Array.from(map);
for (let i = 0; i < 400; i++) { mix(entries(map)); mix(entries(arrayOfPairs)); mix(entries(map.entries())); }

// The array iterator's protocol changed after the code was made, the fields are not what the
// step reads, and the step does what the program's iterator says.
function sum2(p) { const [a, b] = p; return a + b; }
for (let i = 0; i < 3000; i++) mix(sum2([i, 1]));
const original = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { yield 100; yield 200; };
mix(sum2([1, 2]));
Array.prototype[Symbol.iterator] = original;
mix(sum2([1, 2]));
const nextOriginal = Object.getPrototypeOf([][Symbol.iterator]()).next;
Object.getPrototypeOf([][Symbol.iterator]()).next = function () { return { done: false, value: 7 }; };
mix(sum2([1, 2]));
Object.getPrototypeOf([][Symbol.iterator]()).next = nextOriginal;
mix(sum2([3, 4]));

// A loop that updates a field on one of its two paths and a join after the loop reads it.
function walk(a, n) {
  const st = { i: 0, acc: 0, mode: 0 };
  while (st.i < n) {
    if (a[st.i] > 0) { st.acc += a[st.i]; st.mode = 1; } else if (a[st.i] < 0) { st.mode = 2; }
    st.i++;
  }
  return st.acc * 4 + st.mode;
}
const data = [1, -2, 3, 0, 5, -6, 7, 0, 9];
for (let i = 0; i < 3000; i++) mix(walk(data, 1 + (i % data.length)));
mix(walk([1.5, "x", -1, null, undefined], 5));

print(t);
