// yield* compiled, nested generators, return and throw forwarded, an iterator without throw,
// a plain iterable, and a recursive tree walk as sync-fs has.
function* inner(n) { try { for (let i = 0; i < n; i++) { const got = yield i; if (got) i += got; } return "inner-done"; } finally { log.push("inner-finally"); } }
function* outer(n) { const r = yield* inner(n); yield r.length; yield* [10, 20]; return "outer"; }
function* tree(node) { yield node.v; for (const child of node.kids) yield* tree(child); }
const log = [];
function build(depth) { return { v: depth, kids: depth ? [build(depth - 1), build(depth - 1)] : [] }; }
const root = build(6);
let sum = 0, errors = 0;
for (let round = 0; round < 2000; round++) {
  for (const v of outer(5)) sum += typeof v === "number" ? v : 0;
  const g = outer(10); g.next(); g.next(2); sum += g.return(5).value; 
  const h = outer(10); h.next(); try { h.throw(new Error("x")); } catch (e) { errors++; }
  for (const v of tree(root)) sum += v;
  const noThrow = (function* () { yield* { [Symbol.iterator]() { return { next() { return { value: 1, done: false }; } }; } }; })();
  noThrow.next(); try { noThrow.throw(1); } catch (e) { if (e instanceof TypeError) errors++; }
}
print("delegate", sum, errors, log.length);
