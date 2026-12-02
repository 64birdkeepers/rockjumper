// Generators and async bodies entered compiled at their resumes.
function* count(n) { for (let i = 0; i < n; i++) { const sent = yield i * 2; if (sent) i += sent; } return "end"; }
function* withFinally(log) { try { yield 1; yield 2; yield 3; } finally { log.push("finally"); } }
function* scoped(n) {
  let total = 0;
  for (let i = 0; i < n; i++) {
    let captured = i;
    const get = () => captured + total;
    const back = yield get();
    total += back | 0;
  }
  return total;
}
function* shapes(list) { for (const item of list) { yield item.x + (item.y || 0); } }
function* thrower() { let caught = 0; for (;;) { try { yield caught; } catch (e) { caught += e; } } }
let sum = 0;
for (let round = 0; round < 3000; round++) {
  for (const v of count(20)) sum += v;
  const it = count(30); it.next(); sum += it.next(3).value; sum += it.return(7).value;
  const log = []; const f = withFinally(log); f.next(); f.return(9); sum += log.length;
  const s = scoped(10); let r = s.next(); let steps = 0; while (!r.done) { r = s.next(steps++); } sum += r.value;
  const list = round % 7 ? [{ x: 1 }, { x: 2, y: 3 }] : [{ x: "a" }, { y: 1, x: 1.5 }];
  for (const v of shapes(list)) sum += typeof v === "number" ? v : v.length;
  const t = thrower(); t.next(); t.throw(2); sum += t.throw(3).value;
}
print("generators", sum);
async function add(a, b) { const x = await a; const y = await b; return x + y; }
async function loop(n) { let acc = 0; for (let i = 0; i < n; i++) { acc += await add(i, 1); } return acc; }
(async () => { let total = 0; for (let k = 0; k < 400; k++) total += await loop(20); print("async", total); })();
