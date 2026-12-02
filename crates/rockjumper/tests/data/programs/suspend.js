// Generators and async functions compiled between suspensions, resumed every way with the operands
// left.
function* counter(n) { let s = 0; for (let i = 0; i < n; i++) { const got = yield i * 2; s += got; } return s; }
function* guarded() { let out = 0; try { while (true) { try { out += yield out; } catch (e) { out += 100; } } } finally { out += 1000; } return out; }
function* nested(n) { for (let i = 0; i < n; i++) { const inner = counter(3); let v = inner.next(); let k = 0; while (!v.done) { v = inner.next(k++); } yield v.value + i; } }
async function pipeline(x) { let acc = x; for (let i = 0; i < 20; i++) { acc = await (acc * 1.5 % 1000) + i; if (i == 7) { try { await Promise.reject(new Error("boom")); } catch (e) { acc += e.message.length; } } } return acc; }
async function chain(n) { let t = 0; for (let i = 0; i < n; i++) t += await pipeline(i); return t; }
let total = 0;
for (let r = 0; r < 400; r++) {
  const g = counter(30); let v = g.next(); let sent = 0;
  while (!v.done) { total += v.value; v = g.next(sent++); }
  total += v.value;
  const h = guarded(); h.next(); h.next(1); h.throw(new Error("x")); h.next(2);
  const ret = h.return(7); total += ret.value + (ret.done ? 1 : 0);
  for (const x of nested(4)) total += x;
  const early = counter(10); early.next(); early.next(3); const closed = early.return(5); total += closed.value;
}
chain(50).then((t) => print("suspend " + total + " " + Math.round(t * 1000)), (e) => print("suspend failed " + e));
