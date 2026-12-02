// `yield*` over iterators whose answers the step reads (`Engine::h_delegate_result`), in every
// result shape.
function* gen(n) { for (let i = 0; i < n; i++) yield i; return "g" + n; }
function iterator(results) { let i = 0; return { [Symbol.iterator]() { return this; }, next() { return results[i++]; } }; }
function* outer(inner) { const r = yield* inner; return r; }
function drain(g) { const out = []; let s; while (!(s = g.next()).done) out.push(s.value); out.push("=" + s.value); return out.join(" "); }
var yieldStarResult = (function () {
  const out = [];
  for (let round = 0; round < 50; round++) {
    out.length = 0;
    out.push(drain(outer(gen(3))));
    out.push(drain(outer(iterator([{ value: 1, done: 0 }, { value: 2, done: "" }, { value: 3, done: 1 }]))));
    let reads = 0;
    out.push(drain(outer(iterator([{ value: 7, get done() { reads++; return reads > 1; } }, { value: 8, get done() { reads++; return true; } }]))));
    out.push(drain(outer(iterator([{ done: false, value: 5 }, { done: true, value: 6 }]))));
    // A generator's own results, the realm's layout, with a `done` written to a number.
    const made = [gen(3).next(), gen(3).next(), gen(3).next()];
    made[0].value = 11; made[0].done = 0; made[1].value = 12; made[1].done = 1; made[2].done = true;
    out.push(drain(outer(iterator(made))));
    const g = outer(gen(5)); g.next(); out.push(JSON.stringify(g.return(42)), JSON.stringify(g.next()));
    const h = outer(gen(5)); h.next();
    try { h.throw(new Error("x")); } catch (e) { out.push(e.message); }
  }
  return out.join(" | ");
})();
