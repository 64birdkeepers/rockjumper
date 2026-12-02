// A string joined with `true`, `false`, `undefined` or `null` on either side, as a debug line is
// built, and around it what such a site must still do: a symbol refused, a bigint and an
// object converted, a value that changes kind.
var stringWithWordResult = (function () {
  var log = [];
  function sent(x) { return x > 2; }
  function line(x) { var ret = sent(x); return "write ret = " + ret; }
  function before(x) { var ret = sent(x); return ret + " was sent"; }
  function nothing(x) { var u; return "value " + u + (x & 1 ? " and " + null : ""); }
  var n = 0, last = "";
  for (var i = 0; i < 30000; i++) {
    last = line(i & 7) + "|" + before(i & 3) + "|" + nothing(i);
    n += last.length;
  }
  log.push(n, last);
  // What else the same text meets.
  function any(v) { return "v=" + v; }
  for (var j = 0; j < 20000; j++) any(j & 1 ? true : undefined);
  var others = [any(false), any(null), any(12), any(1.5), any(10n), any({ toString: function () { return "o"; } }), any("s")];
  try { any(Symbol("s")); others.push("no throw"); } catch (e) { others.push(e.constructor.name); }
  log.push(others.join(","));
  return log.join(" | ") === "1548750 | write ret = true|true was sent|value undefined and null"
    + " | v=false,v=null,v=12,v=1.5,v=10,v=o,v=s,TypeError"
    ? "string with word ok" : log.join(" | ");
})();
