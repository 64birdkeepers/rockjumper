// Loose equality of objects and nullish values (`Op::ReferenceEqual`) taken into its branch, each
// compiled as interpreted.
var looseReferencesResult = (function () {
  function same(a, b) { if (a == b) return 1; return 0; }
  function differs(a, b) { if (a != b) return 1; return 0; }
  function withObject(a) { const o = {}; return a == o ? 1 : (a == null ? 2 : 0); }
  function count(list, skip) { let n = 0; for (let i = 0; i < list.length; i++) if (list[i] != skip) n++; return n; }
  const p = { k: 1 }, q = { k: 2 };
  const list = [p, q, null, p, undefined, q];
  function cases() {
    return [same(p, p), same(p, q), same(null, undefined), same(undefined, null), same(null, null), same(p, null), same(undefined, q),
      differs(p, p), differs(p, q), differs(null, undefined), differs(q, undefined),
      withObject(p), withObject(null), withObject(undefined),
      count(list, p), count(list, null), count(list, undefined), count(list, q)].join(",");
  }
  const reference = cases();
  let same_ = true;
  for (let i = 0; i < 20000 && same_; i++) same_ = cases() === reference;
  // What the compiled code never met, a side that is no object and not nullish leaves it.
  const coerces = { valueOf() { return 3; } };
  const late = [same(3, 3), same(3, coerces), same("a", "a"), differs(0, null), count([1, 2, p], 2)].join(",");
  return same_ && reference === "1,0,1,1,1,0,0,0,1,0,1,0,2,2,4,4,4,4" && late === "1,1,1,1,2"
    ? "loose references ok"
    : "loose references failed " + cases() + " against " + reference + " / " + late;
})();
