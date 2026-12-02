// `WeakMap` and `WeakSet` lookups from compiled code, held and unholdable keys, deletions and
// foreign receivers.
var weakLookupsResult = (function () {
  var log = [];
  var wm = new WeakMap(), ws = new WeakSet();
  var keys = [], others = [];
  for (var i = 0; i < 16; i++) { var k = { i: i }; keys.push(k); others.push({ i: i }); wm.set(k, i * 2); ws.add(k); }
  var sym = Symbol("held");
  wm.set(sym, "symbol"); ws.add(sym);
  function get(m, k) { return m.get(k); }
  function has(m, k) { return m.has(k); }
  function brand(s, k) { return s.has(k); }
  var sum = 0, hits = 0, brands = 0;
  for (var j = 0; j < 40000; j++) {
    var k = (j & 1) ? keys[j & 15] : others[j & 15];
    var v = get(wm, k);
    if (v !== undefined) sum += v;
    if (has(wm, k)) hits++;
    if (brand(ws, k)) brands++;
  }
  log.push(sum === 320000 && hits === 20000 && brands === 20000);
  log.push(get(wm, "x") === undefined && has(wm, 3) === false && brand(ws, undefined) === false);
  log.push(get(wm, Symbol.for("registered")) === undefined && brand(ws, Symbol.for("registered")) === false);
  log.push(get(wm, sym) === "symbol" && has(wm, sym) && brand(ws, sym));
  wm.delete(keys[3]); ws.delete(keys[3]);
  log.push(get(wm, keys[3]) === undefined && !has(wm, keys[3]) && !brand(ws, keys[3]));
  wm.set(keys[3], "back"); ws.add(keys[3]);
  log.push(get(wm, keys[3]) === "back" && has(wm, keys[3]) && brand(ws, keys[3]));
  var threw = 0;
  try { get(new Map([[keys[0], 1]]), keys[0]); } catch (e) { threw += e instanceof TypeError ? 1 : 0; }
  try { brand(new Set([keys[0]]), keys[0]); } catch (e) { threw += e instanceof TypeError ? 1 : 0; }
  log.push(threw === 0 || threw === 2);
  log.push(get(new Map([[keys[0], 7]]), keys[0]) === 7 && brand(new Set([keys[0]]), keys[0]) === true);
  var thrown = false;
  try { WeakMap.prototype.get.call(new Map(), keys[0]); } catch (e) { thrown = e instanceof TypeError; }
  log.push(thrown);
  return log.every(Boolean) ? "weak lookups ok" : "weak lookups failed " + JSON.stringify(log);
})();
