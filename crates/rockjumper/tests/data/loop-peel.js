// Loops whose first turn the Fast tier writes out before them, with what the loop proper may not
// carry over changed inside it.
var loopPeelResult = (function () {
  function sum(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i]; return s; }
  function grow(a) { let n = 0; for (let i = 0; i < a.length && i < 50; i++) { if (a[i] === 3) a.push(9); n += a[i]; } return n + a.length * 100; }
  function widen(a, x) { for (let i = 0; i < a.length; i++) a[i] = a[i] + x; return a[0] + a[a.length - 1]; }
  function fields(o, k) { let t = 0; for (let i = 0; i < k; i++) { o.v = o.v + 1; t += o.v; } return t; }
  function firstAbove(a, limit) { let at = -1, seen = 0; for (let i = 0; i < a.length; i++) { seen++; if (a[i] > limit) { at = i; break; } } return at * 1000 + seen; }
  function appendAll(a, k) { let s = 0; for (let i = 0; i < k; i++) { s += a[0]; a[a.length] = i; a[0] = i; } return s * 1000 + a.length; }
  function odds(a) { let s = 0; for (let i = 0; i < a.length; i++) { if (a[i] % 2 === 0) continue; s += a[i]; } return s; }
  function cases() {
    const ints = [1, 2, 3, 4, 5, 6];
    return [sum(ints), sum([]), sum([1.5, 2.5]), grow([1, 2, 3, 4]), widen([1, 2, 3], 1), widen([1, 2, 3], 0.5),
      fields({ v: 1 }, 5), fields({ v: 1 }, 0), firstAbove(ints, 3), firstAbove(ints, 10), firstAbove([], 1),
      odds(ints), odds([]), appendAll([5, 6], 40), appendAll([7], 0)].join(",");
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 20000 && same; i++) same = cases() === reference;
  const late = [sum([1, "2", 3]), sum([1, , 3]), fields({ w: 1, v: 2 }, 3), odds([1, 2.5, 3])].join(",");
  return same && late === "123,NaN,12,6.5" ? "loop peel ok" : "loop peel failed " + cases() + " against " + reference + " / " + late;
})();
