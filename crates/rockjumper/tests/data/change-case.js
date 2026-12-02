// `toLowerCase` and `toUpperCase` from compiled code, unchanged strings, ASCII, Latin-1, final
// sigma, `ß`, ropes and a replaced method.
var changeCaseResult = (function () {
  var log = [];
  var words = ["Abc", "abc", "ÄÖ", "ß", "ΣΑΣ x", "ǅ", "MiXeD" + "rope".repeat(3)];
  function lower(s) { return s.toLowerCase(); }
  function upper(s) { return s.toUpperCase(); }
  var out = "";
  for (var i = 0; i < 20000; i++) {
    var w = words[i % words.length];
    out = lower(w) + "|" + upper(w);
  }
  log.push(out === "abc|ABC");
  log.push(lower("abc") === "abc" && upper("ABC") === "ABC");
  log.push(lower("ΣΑΣ x") === "σας x" && upper("ß") === "SS");
  var map = new Map([["name", 1]]);
  var found = 0;
  for (var i = 0; i < 20000; i++) if (map.get(lower(i & 1 ? "NAME" : "Name")) === 1) found++;
  log.push(found === 20000);
  var lowerCase = String.prototype.toLowerCase;
  String.prototype.toLowerCase = function () { return "replaced"; };
  log.push(lower("ABC") === "replaced");
  String.prototype.toLowerCase = lowerCase;
  log.push(lower("ABC") === "abc");
  return log.every(Boolean) ? "change case ok" : "change case failed " + JSON.stringify(log);
})();
