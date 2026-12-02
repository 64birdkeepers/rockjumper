// Doubles written back to fields and elements by compiled code, NaN payloads canonical so no bits
// pass for a tag or pointer.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Object.is(v, -0) ? 5 : v !== v ? 3 : Math.round(v * 64) | 0;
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
const exact = (v) => text(Object.is(v, -0) ? "-0" : v);
const attempt = (f) => { try { mix(f()); } catch (e) { text(e.constructor.name); } };

// A NaN with the payload asked for, made in a typed array, what a read of it gives is a double the
// engine did not make.
const bits = new Float64Array(1), words = new Uint32Array(bits.buffer);
const nanWith = (hi, lo) => { words[1] = hi; words[0] = lo; return bits[0]; };
const payloads = [
  [0x7ff80000, 0], [0x7ff80000, 1], [0x7ff00000, 1], [0xfff80000, 0], [0xfff90000, 5], [0xfffa0000, 7], [0xfffb0000, 0x12345678],
  [0xfffc0000, 3], [0xfffd0000, 9], [0xfffe0000, 11], [0xffff0000, 13], [0xfff9ffff, 0xffffffff], [0x7fffffff, 0xffffffff],
  [0xffffffff, 0xffffffff], [0xfff98000, 0], [0xfffa0000, 0xdeadbeef], [0xfffc8000, 0x1000],
];
const isNaNOnly = (v) => typeof v === "number" && v !== v && String(v) === "NaN" && Object.is(v, NaN);

// A NaN with a payload, through arithmetic of every depth from one to thirty, into a field and an
// element.
const steps = ["v = v * 1.5;", "v = v + p.a;", "v = v - 0.25;", "v = v / 3;", "v = Math.abs(v);", "v = Math.min(v, 1e9);", "v = Math.max(v, -1e9);",
  "v = Math.floor(v * 4) / 4;", "v = Math.sqrt(v * v);", "v = v - p.c;", "v = -v;", "v = v % 5.5;"];
const src = new Float64Array(16);
for (let i = 0; i < 16; i++) src[i] = i * 0.75 - 4;
const chains = [];
for (let depth = 1; depth <= 30; depth++) {
  const body = ["let v = src[i & 15];"];
  for (let k = 0; k < depth; k++) body.push(steps[(k * 3 + depth) % steps.length]);
  body.push("p.b = v; q[i & 3] = v; return p.b;");
  chains.push(new Function("p", "src", "i", "q", body.join("\n")));
}
class Pair { constructor() { this.a = 0.5; this.b = 1.5; this.c = 2; this.d = -0; } }
for (let round = 0; round < 3; round++) {
  for (let depth = 0; depth < chains.length; depth++) {
    const p = new Pair(), q = [0.5, 1.5, 2, 3.25];
    for (let i = 0; i < 400; i++) {
      // The payload is in the element this turn reads on one turn in three, and the others are
      // numbers.
      const [hi, lo] = payloads[(i + depth) % payloads.length], at = i & 15;
      if (i % 3 === 0) src[at] = nanWith(hi, lo);
      p.a = 0.5;
      const r = chains[depth](p, src, i, q);
      mix(r); mix(p.b); mix(q[i & 3]);
      src[at] = at * 0.75 - 4;
    }
  }
}
// And the check that matters, what came out of the store is a NaN where one went in, and is not one
// otherwise.
function through(p, i) { const v = src[i & 15]; p.a = v * 1; return p.a; }
{
  const p = new Pair();
  for (let k = 0; k < 6000; k++) {
    const [hi, lo] = payloads[k % payloads.length];
    src[k & 15] = nanWith(hi, lo);
    const r = through(p, k);
    mix(isNaNOnly(r)); mix(p.a === p.a); mix(typeof p.a);
    src[k & 15] = k * 0.5;
  }
}

// Round a loop, a double carried by a phi, a NaN entering on one path of it.
function carried(p, w, n) {
  let v = 1;
  for (let i = 0; i < n; i++) { v = v * 0.5 + w[i & 15]; p.a = v; }
  return p.a;
}
function carriedOne(p, w, n) {
  let v = 1, u = 2;
  for (let i = 0; i < n; i++) {
    if (i % 3 === 0) v = w[i & 15]; else v = v * 0.5 + u;
    u = u * 1.0001 - v * 0.0001;
    p.b = v; p.c = u;
  }
  return p.b + p.c;
}
{
  const w = new Float64Array(16);
  for (let k = 0; k < 400; k++) {
    for (let i = 0; i < 16; i++) w[i] = (i + k) % 5 === 0 ? 0.125 * i : 1.0;
    const p = new Pair();
    const [hi, lo] = payloads[k % payloads.length];
    if (k % 4 === 0) w[(k * 3) & 15] = nanWith(hi, lo);
    mix(carried(p, w, 40 + (k & 7))); mix(p.a);
    mix(carriedOne(p, w, 30 + (k & 7))); mix(p.b); mix(p.c);
  }
}

// The same NaNs through everything that keeps a number, an array, a Map's key, a comparison, a
// switch.
function keep(d, i) {
  const o = { x: 0.5, y: 1 };
  o.x = d * 1; o.y = d + 0;
  const a = [0.5, 1.5, 2.5];
  a[i % 3] = d - 0;
  const m = new Map(); m.set(d * 1, i);
  let s = 0;
  switch (true) { case o.x === o.x: s = 1; break; case o.x !== o.x: s = 2; break; default: s = 3; }
  return [isNaNOnly(o.x), isNaNOnly(o.y), isNaNOnly(a[i % 3]), m.get(NaN) === i, a.includes(NaN), a.indexOf(NaN) === -1, s, Math.max(o.x, 1), Math.min(o.y, 1)];
}
for (let k = 0; k < 4000; k++) {
  const [hi, lo] = payloads[k % payloads.length];
  const r = keep(nanWith(hi, lo), k);
  for (let i = 0; i < r.length; i++) mix(r[i]);
}

// A number written in the body, read as a double, the edges, in a loop that makes them hot.
function written(x) {
  return [x * 0.5, x + 3, x - 2147483648, x * -0, x / 4294967295, x + 9007199254740992, x * 1e300, (x + 0.1) + 0.2, x * 2147483647.5, -x,
    x * 0, x - 0, x + 2147483647, x * 4294967296, x / 0.1, x - 1e-320, 0.1 * 3 + x, x * 5e-324, x + 0xfffffffe, x * -1];
}
const edges = [0, -0, 1, -1, 0.5, 2 ** 31, -(2 ** 31), 2 ** 31 - 1, 2 ** 32, 2 ** 53, -(2 ** 53), 1e300, -1e300, 5e-324, 1e-320, NaN, Infinity, -Infinity, 0.1, 3];
for (let round = 0; round < 60; round++) {
  for (const x of edges) { const r = written(x); for (let i = 0; i < r.length; i++) exact(r[i]); }
}
function writtenInt(x) { return [x | 0, (x * 0.5) | 0, x + 1, x - 1, x * 2, x / 2, x % 7, -x, x << 1, x >>> 1, (x + 0.5) | 0]; }
for (let round = 0; round < 60; round++) {
  for (let i = -5; i < 70; i += 3) { const r = writtenInt(i); for (let k = 0; k < r.length; k++) exact(r[k]); }
}
// A site that sees numbers and then something else, the number guard is not taken for granted.
function mixed(x) { return x * 0.5 + 3; }
for (let i = 0; i < 6000; i++) exact(mixed(i));
for (const odd of ["8", true, null, undefined, [4], { valueOf() { return 6; } }, 2n, Symbol("s"), "x", [], {}]) attempt(() => mixed(odd));
for (let i = 0; i < 2000; i++) exact(mixed(i + 0.5));

// A number stored into an old object with a reference stored beside it, the reference outlives the
// garbage.
class Holder { constructor(i) { this.n = 0.5 + i; this.ref = null; this.m = 1; this.any = 0.25; } }
const olds = [];
for (let i = 0; i < 48; i++) olds.push(new Holder(i));
let junk = null;
const churn = (n) => { for (let i = 0; i < n; i++) junk = { a: i, b: [i, i + 1], c: "k" + i }; };
churn(8000);
function store(h, i) { h.n = h.n * 1.0001 + i; h.ref = { i, h, tag: "r" + (i & 7) }; h.m = i; }
function storeAny(h, v) { h.any = v; return h.any; }
for (let i = 0; i < 8000; i++) {
  const h = olds[i % 48];
  store(h, i);
  if (i % 3 === 0) churn(4);
  // The same site stores a number, then an object, then a string, the value is not known to be one.
  mix(storeAny(h, i % 5 === 0 ? { z: i } : i % 5 === 1 ? "s" + i : i * 0.5));
  if (i % 2000 === 0) churn(4000);
}
for (let k = 0; k < olds.length; k++) {
  const h = olds[k];
  mix(h.ref.h === h); mix(h.ref.i); text(h.ref.tag); exact(h.n); mix(h.m); mix(typeof h.any === "object" ? h.any.z : h.any);
}
// A store to an object made in the same body, the barrier is not needed, and nothing else is lost.
function fresh(i) { const o = { x: 0, y: 0, r: null }; o.x = i * 0.25; o.y = o.x + 1; o.r = { o }; return o; }
let last = null;
for (let i = 0; i < 8000; i++) { last = fresh(i); if (i % 3000 === 0) churn(3000); }
mix(last.r.o === last); exact(last.x); exact(last.y);

// Elements, integers and doubles in one run, holes, a run that changes kind under the code that
// reads it.
function total(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }
function scale(a, k) { for (let i = 0; i < a.length; i++) a[i] = a[i] * k + 0.5; return a[a.length - 1]; }
const runs = [[1, 2.5, 3, 4.25, 5], [0.5, -0, 2, NaN, 4], [1, 2, 3, 4, 5], [1.5, 2.5, 3.5], [1, , 3, 4], [2 ** 31, 2 ** 31 + 0.5, -(2 ** 31)]];
for (let round = 0; round < 3000; round++) {
  const a = runs[round % runs.length].slice();
  exact(total(a));
  exact(scale(a, round % 7 === 0 ? 0.5 : 2));
  exact(total(a));
}
for (const odd of [[1, 2, "3"], [1, 2, null], [1, 2, undefined], [{}, 1], [1, 2, 3n]]) attempt(() => total(odd));
const typed = [new Float32Array([1.5, 2.25, 0.1]), new Float64Array([1.5, NaN, -0]), new Int32Array([1, -2, 3]), new Uint8Array([200, 100, 3]), new Int16Array([-5, 7])];
for (let round = 0; round < 2000; round++) { const a = typed[round % typed.length]; exact(total(a)); exact(scale(a, 1)); }

// Bodies, the loop that read the fields ten times a turn.
class Body { constructor(x, y, z, vx, vy, vz, mass) { this.x = x; this.y = y; this.z = z; this.vx = vx; this.vy = vy; this.vz = vz; this.mass = mass; } }
function system() {
  const bodies = [new Body(0, 0, 0, 0, 0, 0, 39.47), new Body(4.84, -1.16, -0.10, 0.606, 2.81, -0.02, 0.037), new Body(8.34, 4.12, -0.4, -1.01, 1.82, 0.008, 0.011),
    new Body(12.89, -15.11, -0.22, 1.08, 0.868, -0.01, 0.0017), new Body(15.37, -25.9, 0.179, 0.979, 0.594, -0.034, 0.002)];
  return bodies;
}
function advance(bodies, dt) {
  const n = bodies.length;
  for (let i = 0; i < n; i++) {
    const bi = bodies[i];
    for (let j = i + 1; j < n; j++) {
      const bj = bodies[j];
      const dx = bi.x - bj.x, dy = bi.y - bj.y, dz = bi.z - bj.z;
      const d2 = dx * dx + dy * dy + dz * dz;
      const mag = dt / (d2 * Math.sqrt(d2));
      bi.vx -= dx * bj.mass * mag; bi.vy -= dy * bj.mass * mag; bi.vz -= dz * bj.mass * mag;
      bj.vx += dx * bi.mass * mag; bj.vy += dy * bi.mass * mag; bj.vz += dz * bi.mass * mag;
    }
  }
  for (let i = 0; i < n; i++) { const b = bodies[i]; b.x += dt * b.vx; b.y += dt * b.vy; b.z += dt * b.vz; }
}
function energy(bodies) {
  let e = 0;
  for (let i = 0; i < bodies.length; i++) {
    const b = bodies[i];
    e += 0.5 * b.mass * (b.vx * b.vx + b.vy * b.vy + b.vz * b.vz);
    for (let j = i + 1; j < bodies.length; j++) { const c = bodies[j]; const dx = b.x - c.x, dy = b.y - c.y, dz = b.z - c.z; e -= (b.mass * c.mass) / Math.sqrt(dx * dx + dy * dy + dz * dz); }
  }
  return e;
}
{
  const bodies = system();
  exact(energy(bodies));
  for (let step = 0; step < 6000; step++) { advance(bodies, 0.01); if (step % 1500 === 0) exact(energy(bodies)); }
  exact(energy(bodies));
  // The same bodies with a NaN in one of them, it spreads to every other, and all of them stay
  // numbers.
  const sick = system();
  sick[2].vx = nanWith(0xfffa0000, 7);
  for (let step = 0; step < 300; step++) advance(sick, 0.01);
  for (const b of sick) { mix(isNaNOnly(b.x)); mix(isNaNOnly(b.vx)); mix(typeof b.mass); }
}

print(t);
