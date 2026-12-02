// `typeof` as compiled code answers it, known kinds, tag tests, folded switches and every kind at
// one site.
function kind(x) {
  switch (typeof x) {
    case "undefined": return 0;
    case "object": return x ? 1 : 2;
    case "function": return 3;
    case "boolean": return 4;
    case "number": return (x | 0) == x ? 5 : 6;
    case "string": return 7;
    case "symbol": return 8;
    case "bigint": return 9;
  }
  return -1;
}
function tests(x) {
  let r = 0;
  if (typeof x === "number") r |= 1;
  if (typeof x == "string") r |= 2;
  if (typeof x === "undefined") r |= 4;
  if (typeof x === "boolean") r |= 8;
  if (typeof x === "symbol") r |= 16;
  if (typeof x === "bigint") r |= 32;
  if (typeof x === "object") r |= 64;
  if (typeof x === "function") r |= 128;
  if ("number" !== typeof x) r |= 256;
  return r;
}
function same(a, b) { return typeof a != typeof b ? false : a == b; }
const values = [0, -0, 1.5, NaN, Infinity, 2 ** 31, "", "s", undefined, null, true, false, Symbol("q"), 1n, {}, [],
  () => 0, class {}, new Proxy({}, {}), new Proxy(() => 0, {}), new Date(0), /x/];
let acc = 0;
const seen = [];
for (let round = 0; round < 20000; round++) {
  for (let i = 0; i < values.length; i++) {
    const answer = tests(values[i]) + 1000 * kind(values[i]) + (same(values[i], values[i]) ? 7 : 0);
    acc = (acc + answer * (i + 1)) | 0;
    if (round === 0) seen.push(answer);
  }
  // The counted integer, every question about its kind is answered when the body is made.
  for (let i = 0; i < 50; i++) acc = (acc + kind(i) + tests(i) + (same(i, i) ? 1 : 0) + (same(i, "x") ? 3 : 0)) | 0;
}
print(acc, seen.join(","));
