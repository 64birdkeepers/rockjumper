// An instruction that only moves a value, on the list of instructions an earlier form handed back
// at.
function counted(n) {
  const limit = n;
  const o = { n: 1, step(x) { return x + this.n + 1; } };
  let s = 0;
  for (let i = 0; i < limit; i++) s = o.step(s);
  return s;
}

// A second shape of the same thing, the bound is a `const` copied out of an outer `const`, which
// is what every kernel and most library loops are written as.
function twice(n) {
  const limit = n;
  let s = 0;
  for (let i = 0; i < limit; i++) { const a = i; const b = a; s += b; }
  return s;
}

var total = 0;
for (var round = 0; round < 40; round++) {
  total += counted(2000);
  total += twice(2000);
}
print(total === 80120000 ? 'avoided-move ok' : 'avoided-move WRONG ' + total);
