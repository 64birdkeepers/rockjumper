// `for…in` as compiled code walks it, and deletions, additions, nested walks, inherited names,
// elements, primitives and `null`.
const out = [];
function walk(o) { const seen = []; for (const k in o) seen.push(k); return seen.join(); }
function walkDel(o) { const seen = []; for (const k in o) { seen.push(k); delete o.c; } return seen.join(); }
function walkAdd(o) { const seen = []; for (const k in o) { seen.push(k); o["n" + seen.length] = 1; } return seen.join(); }
function nested(a, b) { const seen = []; for (const k in a) { for (const j in b) seen.push(k + j); delete a.y; } return seen.join(); }
function Base() {} Base.prototype.inh = 1;
for (let r = 0; r < 3000; r++) {
  const res = [walk({ a: 1, b: 2 }), walkDel({ a: 1, b: 2, c: 3, d: 4 }), walkAdd({ a: 1, b: 2 }),
    nested({ x: 1, y: 2, z: 3 }, { p: 1, q: 2 }), walk([7, 8]), walk("hi"), walk(Object.assign(new Base(), { own: 1 })),
    walk({ 2: 1, b: 2, 1: 3 }), walk(null), walk(5), walk(Object.create(null, { e: { value: 1, enumerable: true } }))];
  if (r === 0 || r === 2999) out.push(res.join(" | "));
}
print(out.join("\n"));
