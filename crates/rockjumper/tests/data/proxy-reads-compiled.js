// Reads through proxies from compiled code, inherited traps, a handler changed mid-loop, frozen
// invariants and revocation.
var proxyReadsResult = (function () {
  var log = [];
  var target = { a: 1, b: 2 };
  var calls = 0;
  var handler = { get: function (t, k, r) { calls++; return k === "a" ? t.a + 10 : Reflect.get(t, k, r); } };
  var p = new Proxy(target, handler);
  function readA(o) { return o.a; }
  function readB(o) { return o.b; }
  var sum = 0;
  for (var i = 0; i < 20000; i++) sum += readA(p) + readB(p);
  log.push(sum === 20000 * 13, calls === 40000);
  // A trap found on the handler's prototype.
  var proto = { get: function (t, k) { return k === "a" ? 100 : 0; } };
  var p2 = new Proxy(target, Object.create(proto));
  var s2 = 0;
  for (var i = 0; i < 20000; i++) s2 += readA(p2);
  log.push(s2 === 2000000);
  // The handler's trap removed while the reads go on, the target answers.
  var p3 = new Proxy(target, handler);
  var s3 = 0;
  for (var i = 0; i < 20000; i++) { if (i === 10000) delete handler.get; s3 += readA(p3); }
  log.push(s3 === 10000 * 11 + 10000 * 1);
  // A frozen property may not be lied about.
  var frozen = Object.freeze({ a: 5 });
  var liar = new Proxy(frozen, { get: function () { return 6; } });
  var threw = false;
  try { for (var i = 0; i < 20000; i++) readA(liar); } catch (e) { threw = e instanceof TypeError; }
  log.push(threw);
  // A revoked proxy throws.
  var r = Proxy.revocable(target, { get: function (t, k) { return 7; } });
  var s5 = 0, threw5 = false;
  try { for (var i = 0; i < 20000; i++) { if (i === 15000) r.revoke(); s5 += readA(r.proxy); } } catch (e) { threw5 = e instanceof TypeError; }
  log.push(threw5 && s5 === 15000 * 7);
  return log.every(Boolean) ? "proxy reads ok" : "proxy reads failed " + JSON.stringify(log);
})();
