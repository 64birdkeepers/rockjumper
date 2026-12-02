// `===` compared by bits where a side is an object, singleton or symbol, then numbers, strings, NaN
// and -0 at the same sites.
const tt = { name: { label: "name" }, num: { label: "num" }, eof: { label: "eof" } };
function scan(tokens, n) {
  let names = 0, nums = 0, nulls = 0;
  for (let i = 0; i < n; i++) {
    const t = tokens[i % tokens.length];
    if (t.type === tt.name) names++;
    else if (t.type !== tt.num) nums += 2;
    if (t.next === null) nulls++;
  }
  return names * 1000000 + nums * 1000 + nulls;
}
function same(a, b) { return a === b; }
const tokens = [{ type: tt.name, next: null }, { type: tt.num, next: {} }, { type: tt.eof, next: null }];
let parts = [scan(tokens, 300000)];
let c = 0;
for (let i = 0; i < 200000; i++) if (same(tokens[i % 3], tokens[0])) c++;
parts.push(c);
// The same sites, meeting values compared by content.
tokens.push({ type: "name", next: 0 }, { type: 7, next: undefined });
parts.push(scan(tokens, 100000));
const s1 = "ab", s2 = "a" + "b".repeat(1);
parts.push(same(s1, s2), same(NaN, NaN), same(0, -0), same(1n, 1n), same(Symbol.iterator, Symbol.iterator), same(true, true), same(null, undefined));
for (let i = 0; i < 50000; i++) if (same(i, i + 0.0)) c++;
parts.push(c);
print("strict-identity", parts.join(" "));
