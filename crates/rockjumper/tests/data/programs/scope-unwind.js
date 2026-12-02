// A body opening a block scope, looping and throwing out to compiled callers, then into a frame
// handed back.
class WTypeError extends Error {}
let calls = 0, thrown = 0, sum = 0;
function check(f) {
  let tracker = new Set(f.seen);
  const note = () => tracker.size;            // captures `tracker`: a scope is pushed for it
  for (let p of f.params) {
    if (!tracker.has(p)) throw new WTypeError("not inferrable: " + p + " in " + f.name);
    sum += note();
  }
  return f.params.length;
}
function visit(f) { calls++; return check(f) + 1; }
function run(fs) {
  let ok = 0;
  for (const f of fs) {
    try { ok += visit(f); } catch (e) { if (!(e instanceof WTypeError)) throw e; thrown++; }
  }
  return ok;
}
const fs = [];
for (let i = 0; i < 3000; i++) fs.push({ name: "op" + i, params: ["a", "b", "c"], seen: i % 4 === 3 ? ["a"] : ["a", "b", "c"] });
let total = 0;
for (let round = 0; round < 8; round++) total += run(fs);
// the same after a global appears, as a suite's next iteration defines its classes afresh
globalThis["late" + total] = 1;
for (let round = 0; round < 8; round++) total += run(fs);
print("scope-unwind " + total + " " + thrown + " " + sum + " " + calls);
