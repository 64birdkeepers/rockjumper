// `a.indexOf(x)` and `Reflect.get(o, k)` from compiled code, bits compared, non-canonical strings,
// holes, numbers, proxies and array-likes.
var indexOfReflectGetResult = (function () {
  var o1 = {}, o2 = {};
  var keys = ["then", "catch", "inspect", "toJSON"];
  var made = ["th" + "en".repeat(1), "x"];
  var holey = [1, , o1]; holey.length = 5;
  var numbers = [1, 2.5, -0, NaN, 3];
  var o = { a: 1, get g() { return this === o ? "self" : "other"; } };
  var p = new Proxy(o, { get: function (t, k, r) { return k === "pr" ? (r === p ? "proxy" : "elsewhere") : Reflect.get(t, k); } });
  function at(a, x) { return a.indexOf(x); }
  function get(t, k) { return Reflect.get(t, k); }
  function getWith(t, k, r) { return Reflect.get(t, k, r); }
  var base = { a: 1, get g() { return this.tag; }, tag: "base" };
  var derived = Object.create(base); derived.own = 7; derived[0] = "e";
  var spilled = {}; for (var j = 0; j < 24; j++) spilled["k" + j] = j;
  var recv = { tag: "recv" };
  var rp = new Proxy(base, { get: function (t, k, r) { return Reflect.get(t, k, r); } });
  var pp = new Proxy({}, { get: function (t, k, r) { return k === "who" ? (r === pp ? "pp" : "other") : undefined; } });
  var seen;
  for (var i = 0; i < 20000; i++) {
    seen = [at(keys, "inspect"), at(keys, "nope"), at(keys, "to" + "JSON"), at([o1, o2], o2), at([o1], o2), at(made, "then"),
      at(holey, o1), at(numbers, 0), at(numbers, NaN), at(numbers, 2.5), at([], o1),
      get(o, "a"), get(o, "g"), get(p, "a"), get(p, "pr"), get([5, 6], 1), get(o, 1),
      getWith(derived, "own", recv), getWith(derived, "a", recv), getWith(derived, "g", recv), getWith(base, "g", recv), getWith(derived, 0, recv),
      getWith(rp, "g", rp), getWith(pp, "who", pp), getWith(pp, "who", recv), getWith(derived, "nope", recv), getWith([4, 5], 1, recv),
      getWith(spilled, "k20", recv), getWith(spilled, "k" + (i & 7), recv)];
  }
  Array.prototype[1] = o2;
  seen.push(at(holey, o2));
  delete Array.prototype[1];
  var threw = "";
  try { get(1, "a"); } catch (e) { threw = e.constructor.name; }
  seen.push(threw);
  var wanted = JSON.stringify([2, -1, 3, 1, -1, 0, 2, 2, -1, 1, -1, 1, "self", 1, "proxy", 6, null,
    7, 1, "recv", "recv", "e", "base", "pp", "other", null, 5, 20, 19999 & 7, 1, "TypeError"]);
  return JSON.stringify(seen) === wanted ? "index of reflect get ok" : "index of reflect get failed " + JSON.stringify(seen);
})();
