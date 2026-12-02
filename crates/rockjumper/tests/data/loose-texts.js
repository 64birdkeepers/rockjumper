// Loose equality of strings, of a string and `null` or `undefined`, and of objects and nullish
// values (`Op::TextOrReferenceEqual`) taken into its branch, each compiled as interpreted.
var looseTextsResult = (function () {
  function same(a, b) { if (a == b) return 1; return 0; }
  function differs(a, b) { if (a != b) return 1; return 0; }
  function is(token, type) { return token.type == type ? 1 : 0; }
  // Made at run time, so the same text under another string than the literal's.
  const made = ["pu", "nc"].join(""), other = ["na", "me"].join("");
  const p = { k: 1 }, q = { k: 2 };
  const t1 = { type: "punc" }, t2 = { type: made }, t3 = {};
  function cases() {
    return [same("punc", "punc"), same("punc", made), same(made, "punc"), same("punc", "name"), same(made, other), same("", ""),
      same("punc", undefined), same(undefined, "punc"), same(null, "x"), same("x", null),
      same(p, p), same(p, q), same(null, undefined),
      differs("punc", made), differs("punc", "name"), differs(undefined, "a"), differs(p, null),
      is(t1, "punc"), is(t2, "punc"), is(t3, "punc"), is(t1, made), is(t1, undefined)].join(",");
  }
  const reference = cases();
  let same_ = true;
  for (let i = 0; i < 20000 && same_; i++) same_ = cases() === reference;
  // Pairs the compiled code never met, which `==` converts, leave it.
  const boxed = { toString() { return "punc"; } };
  const late = [same("punc", boxed), same(boxed, "punc"), same("1", 1), same(1, "1"), same("true", true), same(true, "1"),
    differs("punc", boxed), is({ type: boxed }, "punc")].join(",");
  return same_ && reference === "1,1,1,0,0,1,0,0,0,0,1,0,1,0,1,1,1,1,1,0,1,0" && late === "1,1,1,1,0,1,0,1"
    ? "loose texts ok"
    : "loose texts failed " + cases() + " against " + reference + " / " + late;
})();
