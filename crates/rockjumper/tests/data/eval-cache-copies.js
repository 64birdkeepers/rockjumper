// The eval cache by text, texts built anew found by contents, and programs with functions or
// templates handed out as copies.
var evalCacheResult = (function () {
  function program(n) {
    return "var made" + n + " = [];" +
      " function f" + n + "(k) { var c = 0; return function () { return c += k; }; }" +
      " made" + n + ".push((t => t)`x${" + n + "}`);" +
      " made" + n + ".push(f" + n + "(" + (n + 1) + "));" +
      " made" + n;
  }
  var out = [], firsts = [];
  for (var round = 0; round < 8; round++) {
    for (var n = 0; n < 3; n++) {
      var made = (0, eval)(program(n) + " ");
      var counter = made[1];
      out.push(counter() + counter() + counter());
      if (round === 0) firsts[n] = made[0];
      else out.push(made[0] === firsts[n], made[0][0]);
    }
  }
  // The same text, a direct eval at one place, its own copies too, its locals its own.
  function direct(x) { return eval("var y = x * 2; (function () { return y + x; })") ; }
  for (var k = 0; k < 6; k++) out.push(direct(k)());
  return out.join();
})();
