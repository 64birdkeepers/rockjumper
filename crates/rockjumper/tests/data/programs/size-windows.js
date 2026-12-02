// Cells of every size made together and kept or dropped in turn, each bumped from its size's
// window.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else if (typeof v === "symbol") n = 19;
  else if (typeof v === "function") n = 23;
  else if (typeof v === "object") n = 29;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};
const text = (v) => { for (const ch of String(v)) t = (t * 31 + ch.charCodeAt(0)) | 0; };

// Objects of every record size, from literals the compiler writes out with the size in the code.
function make(i) {
  switch (i % 12) {
    case 0: return { a: i };
    case 1: return { a: i, b: i + 1 };
    case 2: return { a: i, b: i + 1, c: i + 2 };
    case 3: return { a: i, b: 1, c: 2, d: 3, e: 4 };
    case 4: return { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6 };
    case 5: return { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9 };
    case 6: return { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: 10, l: 11, m: 12, n: 13, o: 14 };
    case 7: return { a: i, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, j: 9, k: 10, l: 11, m: 12, n: 13, o: 14, p: 15, q: 16, r: 17, s: 18, t: 19, u: 20, v: 21, w: 22, x: 23 };
    case 8: return [i, i + 1];
    case 9: return [i, 1, 2, 3, 4, 5, 6, 7];
    case 10: return [i, 1.5, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40];
    default: return (x) => x + i;
  }
}
const kept = [];
for (let i = 0; i < 60000; i++) {
  const o = make(i);
  if (i % 7 === 0) kept.push(o);
  if (i % 13 === 0) kept.push(make(i + 5));
}
for (let i = 0; i < kept.length; i++) {
  const o = kept[i];
  if (typeof o === "function") mix(o(i));
  else if (Array.isArray(o)) { mix(o.length); mix(o[0]); mix(o[o.length - 1]); }
  else { const keys = Object.keys(o); mix(keys.length); mix(o.a); mix(o[keys[keys.length - 1]]); }
}

// Classes whose instances are made by `new` at one site over many sizes, the record's size read as
// it runs.
const classes = [];
for (let n = 0; n <= 80; n += 4) {
  const body = [];
  for (let k = 0; k < n; k++) body.push(`this.p${k} = a + ${k};`);
  classes.push(new Function("a", `return class C${n} { constructor() { ${body.join(" ")} } };`)(1));
}
const made = [];
function build(C) { return new C(); }
for (let round = 0; round < 40; round++) {
  for (let c = 0; c < classes.length; c++) {
    const o = build(classes[c]);
    if ((round + c) % 3 === 0) made.push(o);
  }
}
for (const o of made) { const keys = Object.keys(o); mix(keys.length); if (keys.length) mix(o[keys[keys.length - 1]]); }

// Arrays by length, from `new Array(n)`, from literals and by pushing past what they were made
// with.
const arrays = [];
function sized(n) { return new Array(n); }
for (let round = 0; round < 6; round++) {
  for (let n = 0; n <= 70; n++) {
    const a = sized(n);
    for (let i = 0; i < n; i++) a[i] = i * round;
    if (round % 2 === 0) arrays.push(a);
    const b = [];
    for (let i = 0; i < n; i++) b.push(i + round);
    if (round % 3 === 0) arrays.push(b);
  }
  for (const n of [100, 255, 256, 257, 999, 1000, 1001, 2000]) { const a = sized(n); a.fill(round); if (round % 2 === 1) arrays.push(a); }
}
for (const a of arrays) { mix(a.length); mix(a[0]); mix(a[a.length - 1]); }

// Objects that grow past their record, their slots spilling into a run, and runs that grow and are
// replaced.
const grown = [];
for (let i = 0; i < 3000; i++) {
  const o = {};
  const n = 1 + (i % 45);
  for (let k = 0; k < n; k++) o["f" + k] = k + i;
  if (i % 5 === 0) grown.push(o);
}
for (const o of grown) { const keys = Object.keys(o); mix(keys.length); mix(o[keys[keys.length - 1]]); }

// Closures over scopes of several sizes, and iterators, promises and collections between them.
function counter(n) {
  const vars = [];
  let a = 0, b = 1, c = 2;
  if (n % 3 === 0) { var d = 3, e = 4, f = 5, g = 6; vars.push(d, e, f, g); }
  return () => { a += b + c + vars.length; return a + n; };
}
const counters = [];
for (let i = 0; i < 20000; i++) { const f = counter(i); if (i % 9 === 0) counters.push(f); else f(); }
for (const f of counters) { mix(f()); mix(f()); }
const maps = [];
for (let i = 0; i < 4000; i++) {
  const m = new Map(), s = new Set();
  for (let k = 0; k < (i % 30); k++) { m.set(k, k * i); s.add(k); }
  if (i % 11 === 0) maps.push([m, s]);
}
for (const [m, s] of maps) { mix(m.size); mix(s.size); mix(m.get(m.size - 1)); }

// Churn of every size under a heap that keeps a part of it, garbage in every window, survivors
// among it.
let junk = 0;
const survivors = [];
for (let round = 0; round < 30; round++) {
  for (let i = 0; i < 4000; i++) {
    const o = make(i * 3 + round);
    junk += typeof o === "function" ? 1 : Array.isArray(o) ? o.length : 2;
    if (i % 97 === 0) survivors.push(o);
  }
}
mix(junk); mix(survivors.length);
for (const o of survivors) { if (typeof o !== "function") mix(Array.isArray(o) ? o[0] : o.a); }

print(t);
