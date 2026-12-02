// A string joined with a value whose kind the site does not know, as node's write_ joins its
// debug line, on either side: the words, numbers, a bigint, objects and a string, and a symbol,
// which still throws as the engine's own `+` does.
var stringWithAnyResult = (function () {
  var values = [true, false, undefined, null, 7, 1.5, 10n, "s",
    { toString: function () { return "o"; } }, [1, 2], new String("w")];
  function left(v) { return "v=" + v; }
  function right(v) { return v + "=v"; }
  var n = 0, last = "";
  for (var i = 0; i < 40000; i++) {
    var v = values[i % values.length];
    last = left(v) + "|" + right(v);
    n += last.length;
  }
  var seen = values.map(function (v) { return left(v) + "/" + right(v); }).join(",");
  var thrown = [];
  [left, right].forEach(function (join) {
    try { join(Symbol("s")); thrown.push("no throw"); } catch (e) {
      thrown.push(e.constructor.name + ": " + e.message);
    }
  });
  var answer = [n, last, seen, thrown.join(";")].join(" | ");
  return answer === "447292 | v=null|null=v | v=true/true=v,v=false/false=v,"
    + "v=undefined/undefined=v,v=null/null=v,v=7/7=v,v=1.5/1.5=v,v=10/10=v,v=s/s=v,"
    + "v=o/o=v,v=1,2/1,2=v,v=w/w=v | "
    + "TypeError: Cannot convert a Symbol value to a string;"
    + "TypeError: Cannot convert a Symbol value to a string"
    ? "string with any ok" : answer;
})();
