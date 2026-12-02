// `===`, `!==` and the orderings over every kind of value, and a store site adding and overwriting
// a field.
function eq(a, b) { return a === b; }
function neq(a, b) { if (a !== b) return 1; return 0; }
function cmp(a, b) { let n = 0; if (a < b) n += 1; if (a <= b) n += 2; if (a > b) n += 4; if (a >= b) n += 8; return n; }
const s1 = "ab" + "c".repeat(1), s2 = ["a", "b", "c"].join("");
const o = {}, p = {};
const pairs = [[1, 1], [1, 1.5], [0, -0], [NaN, NaN], [1.5, 1.5], [s1, s2], [s1, "abd"], ["x", 1], [o, o], [o, p],
  [undefined, undefined], [undefined, null], [null, null], [true, true], [true, 1], [10n, 10n], [10n, 11n], [10n, 10],
  [2.5, 2], [-1, -1.0], [Infinity, Infinity], [o, undefined], ["", ""], [s1, o]];
let out = [];
for (let round = 0; round < 3000; round++) {
  let acc = 0;
  for (let i = 0; i < pairs.length; i++) {
    const [a, b] = pairs[i];
    acc = acc * 3 + (eq(a, b) ? 1 : 0) + neq(a, b) * 2;
    acc = acc % 1000003;
    if (typeof a === "number" && typeof b === "number") acc = (acc + cmp(a, b)) % 1000003;
  }
  if (round % 1000 === 0) out.push(acc);
}
// A store site that adds and overwrites, meeting new layouts as it goes.
function Node(k) { this.key = k; }
Node.prototype.left = null; Node.prototype.right = null;
function link(a, b, c) { a.left = b; b.right = c; c.left = a; a.right = c; return a; }
let sum = 0;
for (let i = 0; i < 20000; i++) {
  const a = new Node(i), b = new Node(i * 0.5), c = new Node(-i);
  if (i % 7 === 0) b.extra = i;
  if (i % 11 === 0) { c.right = b; }
  link(a, b, c);
  sum += (a.left.key + a.right.key + c.left.key + (b.right === c ? 1 : 0)) | 0;
  if (i % 3 === 0) link(c, a, b);
  sum = sum % 1000000007;
}
out.push(sum);
print(out.join(","));
