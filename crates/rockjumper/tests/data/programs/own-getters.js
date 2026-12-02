// Own getters read as values and callees while they are replaced, removed, differ by object, throw
// or read `this`.
function exportsOf(defs) { const e = {}; for (const k in defs) Object.defineProperty(e, k, { enumerable: true, configurable: true, get: defs[k] }); return e; }
let effects = 0;
const a = exportsOf({ f: () => (x) => x + 1, v: () => 10, me: function () { return this === a ? 5 : 6; } });
const b = exportsOf({ f: () => (x) => x * 2, v: () => 20, me: function () { return this === b ? 7 : 8; } });
function useF(m, x) { return m.f(x); }
function useV(m) { return m.v + m.me; }
let acc = 0;
for (let k = 0; k < 30000; k++) {
  const m = k % 3 === 2 ? b : a;
  acc = (acc + useF(m, k & 15) + useV(m)) | 0;
  if (k === 10000) Object.defineProperty(a, "v", { enumerable: true, configurable: true, get: () => { effects++; return 30; } });
  if (k === 15000) Object.defineProperty(a, "f", { enumerable: true, configurable: true, get: () => (x) => x - 1 });
  // No getter, so the read is undefined.
  if (k === 20000) Object.defineProperty(b, "v", { enumerable: true, configurable: true, set(_) {} });
  if (k === 25000) Object.defineProperty(a, "v", { value: 40, writable: true, enumerable: true, configurable: true });
}
const t = exportsOf({ boom: () => { throw new Error("x"); } });
function readBoom(m) { try { return m.boom; } catch (e) { return -1; } }
for (let k = 0; k < 5000; k++) acc = (acc + readBoom(t)) | 0;
print(acc, effects);
