// `typeof` from compiled code of objects a side table holds, proxies and collections, answered as
// interpreted.
var typeofInternalResult = (function () {
  var log = [];
  var target = {}, fn = function () {}, plain = new Proxy(target, {}), callable = new Proxy(fn, {});
  var revoked = Proxy.revocable(fn, {}); revoked.revoke();
  var nested = new Proxy(callable, {});
  var values = [plain, callable, revoked.proxy, nested, new Map(), new Set(), new WeakMap(), Promise.resolve(), 1, "s", null, undefined, true, Symbol("x"), 2n, fn, {}];
  var expected = ["object", "function", "function", "function", "object", "object", "object", "object", "number", "string", "object", "undefined", "boolean", "symbol", "bigint", "function", "object"];
  function kind(x) { return typeof x; }
  function isObject(x) { return x !== null && typeof x === "object"; }
  var ok = true, objects = 0;
  for (var i = 0; i < 20000; i++) {
    var at = i % values.length;
    ok = ok && kind(values[at]) === expected[at];
    if (isObject(values[at])) objects++;
  }
  log.push(ok, objects === expected.filter(function (name, at) { return name === "object" && values[at] !== null; }).length * Math.floor(20000 / values.length) + expected.slice(0, 20000 % values.length).filter(function (name, at) { return name === "object" && values[at] !== null; }).length);
  return log.every(Boolean) ? "typeof internal ok" : "typeof internal failed " + JSON.stringify(log);
})();
