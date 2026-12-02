// What a generator resume costs, the stretch between `yield`s being only a few instructions.
function* thin(n) { let acc = 0; for (let i = 0; i < n; i++) { acc += i; yield acc; } return acc; }
function step(a, b) { return a * 2 + b; }
function* fat(n) {
  let acc = 0;
  const rec = { x: 1, y: 2, z: 3 };
  for (let i = 0; i < n; i++) {
    let s = 0;
    for (let k = 0; k < 10; k++) s = step(s + rec.x, rec.y) + rec.z;
    acc += s + i;
    yield acc;
  }
  return acc;
}
// A generator resumed with a value, and one closed early, both go through the same resume, and
// the value a `return()` unwinds through a `finally` with is the part a prepared entry can lose.
function* sent() { let total = 0; try { for (let i = 0; i < 40; i++) total += yield total; } finally { total += 1; } return total; }
let total = 0;
for (let r = 0; r < 300; r++) {
  for (const v of thin(60)) total += v;
  for (const v of fat(20)) total += v;
  const g = sent();
  g.next();
  for (let i = 0; i < 20; i++) total += g.next(i).value;
  total += g.return(7).value;
}
print("generator-resume " + total);
