// `s.split(t)` of a literal separator from compiled code, empty separators, edges and a fresh array
// every call, and of a separator of any type: strings, expressions with and without groups, and one
// whose own `Symbol.split` answers.
var stringSplitResult = (function () {
  function bySlash(s) { return s.split("/"); }
  function byNothing(s) { return s.split(""); }
  function byFoo(s) { return s.split("foo"); }
  function byLonger(s) { return s.split("longer"); }
  function byDash(s) { return s.split("-"); }
  function byAny(s, t) { return s.split(t); }
  var hooked = /x/;
  hooked[Symbol.split] = function (s) { return ["own", s]; };
  var seps = [",", /\d+/, /(\d)/, hooked];
  var any, each = [];
  var seen;
  for (var i = 0; i < 20000; i++) {
    each[i & 3] = byAny("a,b1c", seps[i & 3]);
    any = [byAny("a1b22c", seps[1]), byAny("a1b2", seps[2]), byAny("axb", hooked), byAny("p,q", ",")];
    var first = bySlash("p/q");
    first.push("z");
    seen = [bySlash("a/b/c"), bySlash(""), byNothing("abc"), bySlash("a//b"), byFoo("foo"), byLonger("x"),
      byNothing("a😀b").length, byDash("a-" + "b-c"), bySlash("/lead/"), first.length, bySlash("p/q").length,
      bySlash("p/q") !== bySlash("p/q"), byAny("a,b", ",")];
  }
  var boxed = new String("m/n");
  seen.push(bySlash(boxed), byAny("a1b", 1), byAny("abc", undefined), byAny("a,b;c", /[,;]/));
  String.prototype[Symbol.split] = function () { return "hooked"; };
  seen.push(bySlash("a/b"));
  delete String.prototype[Symbol.split];
  var wanted = JSON.stringify([["a", "b", "c"], [""], ["a", "b", "c"], ["a", "", "b"], ["", ""], ["x"], 4, ["a", "b", "c"],
    ["", "lead", ""], 3, 2, true, ["a", "b"], ["m", "n"], ["a", "b"], ["abc"], ["a", "b", "c"], ["a", "b"]]);
  var wantedAny = JSON.stringify([[["a", "b1c"], ["a,b", "c"], ["a,b", "1", "c"], ["own", "a,b1c"]],
    ["a", "b", "c"], ["a", "1", "b", "2", ""], ["own", "axb"], ["p", "q"]]);
  any.unshift(each);
  if (JSON.stringify(any) !== wantedAny) return "string split by any failed " + JSON.stringify(any);
  return JSON.stringify(seen) === wanted ? "string split ok" : "string split failed " + JSON.stringify(seen);
})();
