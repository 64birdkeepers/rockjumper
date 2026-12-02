// Globals read from compiled code after the global object took new globals, after writes, deletes
// and accessors.
globalThis.foldTarget = function () { return 1; };
var globalFoldResult = (function () {
  var log = [];
  function read() { return foldTarget() + (Object === globalThis.Object ? 1 : 0); }
  function sum(n) { var s = 0; for (var i = 0; i < n; i++) s += read(); return s; }
  log.push(sum(10) === 20);
  for (var k = 0; k < 40; k++) globalThis["foldExtra" + k] = k;
  log.push(sum(20000) === 40000);
  foldTarget = function () { return 2; };
  log.push(sum(20000) === 60000);
  delete globalThis.foldTarget;
  var calls = 0;
  Object.defineProperty(globalThis, "foldTarget", { get: function () { calls++; return function () { return 3; }; }, configurable: true });
  log.push(sum(1000) === 4000, calls === 1000);
  return log.every(Boolean) ? "global fold ok" : "global fold failed " + JSON.stringify(log);
})();
