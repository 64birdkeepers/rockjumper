// `parseInt(x)` from compiled code bet to be of an integer, and fractions, large and small doubles,
// `-0`, strings and `undefined`.
var parseIntResult = (function () {
  function pi(x) { return parseInt(x); }
  var sum = 0;
  for (var i = 0; i < 20000; i++) sum += pi(i) + pi(-i) + pi(2147483647);
  var seen = [sum, pi(1.5), pi(-1.5), pi(1e21), pi(0.0000001), Object.is(pi(-0), 0), pi("42px"), pi("0x1A"),
    pi(undefined), pi(" 7 "), pi(2147483648)];
  for (var j = 0; j < 20000; j++) sum += pi(j);
  seen.push(sum);
  var wanted = JSON.stringify([20000 * 2147483647, 1, -1, 1, 1, true, 42, 26, null, 7, 2147483648,
    20000 * 2147483647 + 19999 * 20000 / 2]);
  return JSON.stringify(seen) === wanted ? "parse int ok" : "parse int failed " + JSON.stringify(seen);
})();
