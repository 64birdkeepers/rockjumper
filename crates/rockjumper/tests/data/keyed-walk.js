// `object[key]` by canonical names the shared table cannot answer, own data, inherited data,
// absence, getters, proxies and lazy names.
var keyedWalkResult = (function () {
  var log = [];
  function Table() { this.toString = undefined; this.valueOf = undefined; }
  var names = []; for (var i = 0; i < 64; i++) names.push("k" + i);
  var sum = 0, misses = 0;
  for (var round = 0; round < 300; round++) {
    var t = new Table();
    for (var i = 0; i < 20; i++) {
      t[names[(round + i) % 64]] = i + 1;
      var v = t[names[(round * 3 + i) % 64]];
      if (v === undefined) misses++; else sum += v;
    }
  }
  log.push(sum > 0 && misses > 0);
  var proto = { inherited: 7 };
  Object.defineProperty(proto, "getter", { get: function () { return this.own * 2; } });
  var o = Object.create(proto); o.own = 21;
  var keys = ["own", "inherited", "getter", "missing", "toString"];
  var seen = [];
  for (var r = 0; r < 2000; r++) {
    var x = Object.create(proto); x.own = 21; x["n" + (r % 50)] = r;
    seen = keys.map(function (k) { return typeof x[k] === "function" ? "fn" : x[k]; });
  }
  log.push(seen.join() === "21,7,42,,fn");
  var trapped = new Proxy({}, { get: function (target, key) { return "trap:" + String(key); } });
  var behind = Object.create(trapped); behind.mine = 1;
  var got = [];
  for (var r = 0; r < 500; r++) { var y = Object.create(behind); y["m" + (r % 30)] = 1; got = [y["mine"], y["other"]]; }
  log.push(got[0] === 1 && got[1] === "trap:other");
  function f(a, b) {}
  var fk = ["length", "name", "prototype"];
  var fv = fk.map(function (k) { return k === "prototype" ? typeof f[k] : f[k]; });
  log.push(fv.join() === "2,f,object");
  // A canonical string that spells an index is no name, the element, not a slot.
  var withIndex = { 12: "twelve" }; var ik = ["12", "1" + "2"];
  var iv = []; for (var r = 0; r < 300; r++) { var z = Object.create(withIndex); z["q" + (r % 20)] = 1; iv = ik.map(function (k) { return z[k]; }); }
  log.push(iv.join() === "twelve,twelve");
  var g = globalThis; var gk = ["Math", "JSON", "Reflect"];
  log.push(gk.every(function (k) { return typeof g[k] === "object"; }));
  return log.every(Boolean) ? "keyed walk ok" : "keyed walk failed " + JSON.stringify(log);
})();
