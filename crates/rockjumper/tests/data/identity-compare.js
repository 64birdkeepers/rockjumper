// `===` at sites of canonical strings, objects and singletons compiled to a bit compare, then a
// non-canonical equal string.
var identityCompareResult = (function () {
  var log = [];
  var A = "group", B = "line", C = "indent", D = "fill", node = { type: "x" };
  function kind(t) {
    switch (t) {
      case A: return 1;
      case B: return 2;
      case C: return 3;
      case D: return 4;
      case node: return 5;
      case undefined: return 6;
    }
    return 0;
  }
  var seen = [A, B, C, D, node, undefined, "other", Symbol.iterator];
  var sum = 0;
  for (var i = 0; i < 30000; i++) sum += kind(seen[i % seen.length]);
  log.push(sum === 30000 / 8 * 21);
  var fresh = ["gr" + "oup".slice(0), ("xline").slice(1), ["in", "dent"].join(""), "fil".concat("l")];
  var got = [];
  for (var i = 0; i < 20000; i++) got[i & 3] = kind(fresh[i & 3]);
  log.push(got.join(",") === "1,2,3,4");
  log.push(kind(1) === 0 && kind(null) === 0 && kind({ type: "x" }) === 0);
  // `==` of two strings is `===` of them, but its site's feedback says nothing of canonical ones.
  function same(a, b) { return a == b; }
  var hits = 0;
  for (var i = 0; i < 20000; i++) hits += same(seen[i & 3], A) ? 1 : 0;
  for (var i = 0; i < 20000; i++) hits += same(fresh[i & 3], A) ? 1 : 0;
  log.push(hits === 10000);
  return log.every(Boolean) ? "identity compare ok" : "identity compare failed " + JSON.stringify(log);
})();
