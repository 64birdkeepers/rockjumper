// An inlined callee returning on several paths answers a phi, and the caller asks only what the
// phi's type leaves open.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 3000; r++) f(...rest); return f(...rest); }

function ints(i) { if (i & 1) return i; return -i; }
function numbers(i) { if (i & 1) return i; return i * 0.5; }
function doubles(i) { if (i & 1) return i + 0.25; return i * 0.125; }
function numberOrString(i) { if (i % 3 === 0) return "7"; return i; }
function numberOrUndefined(i) { if (i % 4 === 0) return undefined; return i; }
function numberOrNull(i) { if (i % 4 === 1) return null; return i; }
function numberOrBool(i) { if (i & 1) return true; return i; }
function numberOrBig(i) { if (i % 7 === 6) return 5n; return i; }
function objectOrNull(i, o) { if (i & 1) return null; return o; }
function arrays(i, a, b) { if (i % 3 === 0) return a; if (i % 3 === 1) return b; return a; }
function stringOrString(i) { if (i & 1) return "odd"; return "even" + i; }
function intsFrom(i) { if (i > 5) return i | 0; if (i > 3) return i >> 1; return i << 2; }
function wide(i) { if (i < 2) return 2147483647; if (i < 4) return i; return 0.5; }

function useAdd(f, n) { let s = 0; for (let i = 0; i < n; i++) s = s + f(i) * 2; return s; }
function useIndex(f, a, n) { let s = 0; for (let i = 0; i < n; i++) { const v = a[f(i) & 7]; s += v === undefined ? 100 : v; } return s; }
function useCompare(f, n) { let s = 0; for (let i = 0; i < n; i++) { if (f(i) < 3) s += 1; else if (f(i) >= 3.5) s += 2; else s += 4; } return s; }
function useBits(f, n) { let s = 0; for (let i = 0; i < n; i++) s = (s ^ (f(i) << 1)) | 0; return s; }
function useConcat(f, n) { let s = ""; for (let i = 0; i < n; i++) s += f(i) + ","; return s; }
function useProp(f, o, n) { let s = 0; for (let i = 0; i < n; i++) { const v = f(i, o); s += v === null ? 1 : v.x; } return s; }
function useSum(f, n) { let s = 0; for (let i = 0; i < n; i++) s += f(i); return s; }
const table = [10, 20, 30, 40, 50, 60, 70, 80];
const o = { x: 3 }, p = { x: 4, y: 5 };
for (const f of [ints, numbers, doubles, intsFrom, wide]) {
  out.push(warm(useAdd, f, 12), warm(useIndex, f, table, 12), warm(useCompare, f, 12), warm(useBits, f, 12), warm(useSum, f, 12));
}
// The same bodies, now over returns that are not all numbers.
for (const f of [numberOrString, numberOrUndefined, numberOrNull, numberOrBool]) {
  out.push(useAdd(f, 12), useCompare(f, 12), useBits(f, 12), useSum(f, 12), useConcat(f, 6));
}
out.push(warm(useSum, numberOrString, 12), useSum(numberOrBig, 5), useAdd(numberOrBig, 6));
out.push(warm(useProp, objectOrNull, o, 10), useProp(objectOrNull, p, 10));
out.push(warm(useConcat, stringOrString, 6), useConcat(stringOrString, 9));
out.push(warm((n) => { let s = 0; for (let i = 0; i < n; i++) s += arrays(i, table, [1, 2])[i & 1]; return s; }, 9));
// The first call is the long one, entered part-way through, with a callee that returned a number
// each way.
out.push(useSum(numbers, 400000), useSum(numberOrString, 5), useSum(ints, 300001), useAdd(numberOrUndefined, 7));

print(out.map((v) => typeof v === "bigint" ? v + "n" : v).join(" "));
