// `s.charAt(i)` from compiled code inside and outside the string, wide units and fractional
// indices.
var charAtOutsideResult = (function () {
  var log = [];
  var words = ["  hello ", "world  ", " x", "été", "中文"];
  function at(s, i) { return s.charAt(i); }
  var out = "";
  for (var k = 0; k < 30000; k++) out = at(words[k % 5], k & 3);
  log.push(out === words[29999 % 5].charAt(29999 & 3));
  var built = "";
  for (var k = 0; k < 40; k++) built += at(words[k % 5], k & 7) || "_";
  var expected = "";
  for (var k = 0; k < 40; k++) expected += words[k % 5].charAt(k & 7) || "_";
  log.push(built === expected);
  log.push(at("abc", 3) === "" && at("abc", -1) === "" && at("abc", 2) === "c");
  log.push(at("中文", 1) === "文" && at("", 0) === "");
  log.push(at("abc", 1.7) === "b");
  return log.every(Boolean) ? "char at ok" : "char at failed " + JSON.stringify(log);
})();
