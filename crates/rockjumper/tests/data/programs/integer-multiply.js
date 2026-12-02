// `Math.imul` done by the body, at truncation edges, non-numbers and both operand orders.
function pair(a, b) { return Math.imul(a, b); }
function hash(n) { let h = 0; for (let i = 0; i < n; i++) h = Math.imul(h, 31) + i | 0; return h; }
function mixed(n) { let h = 1; for (let i = 0; i < n; i++) h = Math.imul(h, 1.5) ^ i; return h; }
// A literal on one side and an unboxed value on the other in both orders, which use different code.
function constLeft(x) { return Math.imul(3, x); }
function constRight(x) { return Math.imul(x, 3); }
function bothWays(n) {
  let h = 0;
  const odd = [1.5, 7, -3.25, 2147483648, "5", 0];
  for (let i = 0; i < n; i++) { const v = odd[i % odd.length]; h = (h + constLeft(v) + constRight(v)) | 0; }
  return h;
}
const values = [0, -0, 1, -1, 3.75, -1.75, 2147483647, -2147483648, 2147483648, -2147483649,
                4294967295, 4294967296, 4294967297, 1e21, NaN, Infinity, -Infinity,
                Number.MAX_VALUE, Number.MIN_VALUE, undefined, null, true, false, "7", " 0x20 "];
let total = 0, log = [];
for (let r = 0; r < 300; r++) {
  for (const a of values) for (const b of values) total = (total + pair(a, b)) | 0;
  total = (total + hash(200) + mixed(50) + bothWays(60)) | 0;
}
// The two conversions run left to right, and the first one throwing stops the second.
const order = [];
pair({ valueOf() { order.push("left"); return 3.75; } }, { valueOf() { order.push("right"); return 4.75; } });
try { pair({ valueOf() { order.push("throws"); throw 1; } }, { valueOf() { order.push("never"); return 1; } }); } catch (e) { order.push("caught"); }
// Not the realm's own `Math.imul`, an ordinary call, whatever the site had learned.
const other = { imul: (a, b) => a + b };
log.push(other.imul(2, 3));
log.push(Math.imul(-1, -1), Math.imul(4294967295, 5), Math.imul(2 ** 63 + 2048, 3), Math.imul(NaN, 7));
print("integer-multiply " + total + " " + order.join(",") + " " + log.join(","));
