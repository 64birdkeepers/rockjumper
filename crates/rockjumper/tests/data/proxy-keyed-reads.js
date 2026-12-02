// Computed reads through proxies from compiled code, by a symbol and by a name, the key and the
// receiver changed under the site, a handler changed mid-loop, frozen invariants and revocation.
var proxyKeyedReadsResult = (function () {
  var log = [];
  var sym = Symbol("administration"), other = Symbol("other");
  var target = { a: 1, b: 2 };
  target[sym] = 5; target[other] = 9;
  var calls = 0, receivers = 0, keys = 0;
  var handler = {
    get: function (t, k, r) {
      calls++;
      if (r === p) receivers++;
      if (k === sym) keys++;
      return k === sym ? t[sym] + 10 : Reflect.get(t, k, r);
    }
  };
  var p = new Proxy(target, handler);
  function read(o, k) { return o[k]; }
  function readName(o, k) { return o[k]; }
  var sum = 0;
  for (var i = 0; i < 20000; i++) sum += read(p, sym) + readName(p, "b");
  log.push(sum === 20000 * 17, calls === 40000, receivers === 40000, keys === 20000);
  // Another key at the same site goes to the trap as that key.
  calls = 0;
  var s1 = 0;
  for (var i = 0; i < 20000; i++) s1 += read(p, i % 2 ? sym : other);
  log.push(s1 === 10000 * 15 + 10000 * 9, calls === 20000);
  // And another receiver, an ordinary object and one with the key up its chain.
  function readMixed(o, k) { return o[k]; }
  var plain = {}; plain[sym] = 3;
  var child = Object.create(plain);
  var s2 = 0;
  for (var i = 0; i < 30000; i++) s2 += readMixed(i % 3 === 0 ? p : i % 3 === 1 ? plain : child, sym);
  log.push(s2 === 10000 * 15 + 20000 * 3);
  // A trap found on the handler's prototype.
  function readInherited(o, k) { return o[k]; }
  var proto = { get: function (t, k) { return k === sym ? 100 : 0; } };
  var p2 = new Proxy(target, Object.create(proto));
  var s3 = 0;
  for (var i = 0; i < 20000; i++) s3 += readInherited(p2, sym);
  log.push(s3 === 2000000);
  // The handler's trap replaced and then removed while the reads go on.
  function readChanging(o, k) { return o[k]; }
  var changing = { get: function (t, k) { return 1; } };
  var p3 = new Proxy(target, changing);
  var s4 = 0;
  for (var i = 0; i < 30000; i++) {
    if (i === 10000) changing.get = function (t, k) { return 2; };
    if (i === 20000) delete changing.get;
    s4 += readChanging(p3, sym);
  }
  log.push(s4 === 10000 * 1 + 10000 * 2 + 10000 * 5);
  // A frozen property may not be lied about, under a symbol either.
  function readFrozen(o, k) { return o[k]; }
  var solid = {}; solid[sym] = 5; Object.freeze(solid);
  var liar = new Proxy(solid, { get: function () { return 6; } });
  var honest = new Proxy(solid, { get: function () { return 5; } });
  var threw = false, s5 = 0;
  for (var i = 0; i < 20000; i++) s5 += readFrozen(honest, sym);
  try { for (var i = 0; i < 20000; i++) readFrozen(liar, sym); } catch (e) { threw = e instanceof TypeError; }
  log.push(threw, s5 === 100000);
  // An accessor without a getter that cannot be changed answers undefined or nothing.
  function readAccessor(o, k) { return o[k]; }
  var bare = {}; Object.defineProperty(bare, sym, { set: function () {}, configurable: false });
  var threw6 = false;
  var fine = new Proxy(bare, { get: function () { return undefined; } });
  var wrong = new Proxy(bare, { get: function () { return 1; } });
  var s6 = 0;
  for (var i = 0; i < 20000; i++) s6 += readAccessor(fine, sym) === undefined ? 1 : 0;
  try { for (var i = 0; i < 20000; i++) readAccessor(wrong, sym); } catch (e) { threw6 = e instanceof TypeError; }
  log.push(threw6, s6 === 20000);
  // A revoked proxy throws.
  function readRevoked(o, k) { return o[k]; }
  var r = Proxy.revocable(target, { get: function (t, k) { return 7; } });
  var s7 = 0, threw7 = false;
  try { for (var i = 0; i < 20000; i++) { if (i === 15000) r.revoke(); s7 += readRevoked(r.proxy, sym); } } catch (e) { threw7 = e instanceof TypeError; }
  log.push(threw7 && s7 === 15000 * 7);
  // A proxy of a proxy asks both, and a trap that throws is the read's throw.
  function readNested(o, k) { return o[k]; }
  var inner = 0;
  var nested = new Proxy(new Proxy(target, { get: function (t, k, r) { inner++; return Reflect.get(t, k, r); } }), {});
  var s8 = 0;
  for (var i = 0; i < 20000; i++) s8 += readNested(nested, sym);
  log.push(s8 === 100000, inner === 20000);
  function readThrowing(o, k) { return o[k]; }
  var fuse = 0, caught = 0;
  var thrower = new Proxy(target, { get: function () { if (++fuse % 1000 === 0) throw new RangeError("fuse"); return 1; } });
  var s9 = 0;
  for (var i = 0; i < 20000; i++) { try { s9 += readThrowing(thrower, sym); } catch (e) { if (e instanceof RangeError) caught++; } }
  log.push(s9 === 19980, caught === 20);
  // The `this` of a method called on a proxy, read by a symbol, as a wrapped array's methods do.
  var methods = { size: function () { var admin = this[sym]; return admin + 1; } };
  var wrapped = new Proxy(target, { get: function (t, k, r) { return k === "size" ? methods.size : k === sym ? 41 : t[k]; } });
  var s10 = 0;
  for (var i = 0; i < 20000; i++) s10 += wrapped.size();
  log.push(s10 === 20000 * 42);
  // An index and a name that is no canonical one stay the general read's.
  function readAny(o, k) { return o[k]; }
  var list = new Proxy([10, 20, 30], { get: function (t, k) { return typeof k === "string" && k.length === 1 ? t[k] * 2 : t[k]; } });
  var s11 = 0;
  for (var i = 0; i < 30000; i++) s11 += readAny(list, i % 3);
  var built = 0;
  for (var i = 0; i < 20000; i++) built += readAny(p, "ab".slice(i % 2, i % 2 + 1));
  log.push(s11 === 10000 * 120, built === 10000 * 1 + 10000 * 2);
  return log.every(Boolean) ? "proxy keyed reads ok" : "proxy keyed reads failed " + JSON.stringify(log);
})();
