// A captured variable written and read back in one turn, as a seeded `Math.random` keeps its seed,
// every write visible to the interpreter.
let seed = 49734321;
function next() {
  seed = ((seed + 0x7ed55d16) + (seed << 12)) & 0xffff_ffff;
  seed = ((seed ^ 0xc761c23c) ^ (seed >>> 19)) & 0xffff_ffff;
  seed = ((seed + 0x165667b1) + (seed << 5)) & 0xffff_ffff;
  seed = ((seed + 0xd3a2646c) ^ (seed << 9)) & 0xffff_ffff;
  seed = ((seed + 0xfd7046c5) + (seed << 3)) & 0xffff_ffff;
  seed = ((seed ^ 0xb55a4f09) ^ (seed >>> 16)) & 0xffff_ffff;
  return (seed >>> 0) / 0x1_0000_0000;
}
// Two writes with a check between them that fails late, the hand-back must see the first write.
let state = 0;
let seen = 0;
function twice(x) {
  state = state + 1;
  const y = x.k * 2;          // a property read that deopts once `x` changes layout
  state = state + y;
  return state;
}
// A sum tree with a subtraction, a constant above 2^31 and a shifted operand, under `| 0`.
function mix(a, b) { return ((a - 0x9e3779b9) + (b << 7) - (a >>> 3) + 0xdeadbeef) | 0; }
let acc = 0;
let total = 0;
for (let i = 0; i < 60000; i++) {
  total += next();
  const x = i < 50000 ? { k: i & 7 } : { j: 0, k: i & 3 };
  acc = (acc + twice(x)) | 0;
  if (i === 55000) seen = state;
  acc = (acc + mix(acc, i)) | 0;
  acc = (acc + ((i / 4) | 0) + ((i / 1024) * 1024 | 0)) | 0;
}
print(total.toFixed(6), acc, seen, state, seed);
