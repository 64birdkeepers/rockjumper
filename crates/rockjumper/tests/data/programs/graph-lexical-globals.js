// A script's `let` and `const` read and written from compiled code, dead zones and captured writes.
const table = { scale: 3, offset: 7 };
let counter = 0;
function useGlobals(i) { return table.scale * i + table.offset + counter; }
function checkedStore(i) {
  let x;
  { if (i < 0) { } }
  let y = i; y = y + 1;
  const bump = () => { x = y * 2; return x; };
  return bump() + (x | 0);
}
function lateLet(i) { try { return early + i; } catch (e) { return -1; } }
const shapes = [{ a: 1, v: 2 }, { b: 2, v: 3 }, { c: 3, v: 4 }, { d: 4, v: 5 }, { e: 5, v: 6 }, { f: 6, v: 7 }];
function afterEffect(i) { let acc = 1; const o = shapes[i % 6]; acc += o.v; acc *= o.v; return acc + Math.floor(i / 3); }
let t = 0;
for (let i = 0; i < 30000; i++) {
  counter = i & 3;
  t += useGlobals(i) + checkedStore(i) + lateLet(i) + afterEffect(i);
}
let early = 5;
for (let i = 0; i < 3000; i++) t += lateLet(i);
print(t);
