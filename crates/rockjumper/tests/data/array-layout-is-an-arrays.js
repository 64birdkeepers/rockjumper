// A plain array's layout is an array's alone, so compiled `push`, `pop` and `shift` must not take a
// promise with the same record for an array.
var arrayLayoutIsAnArraysResult = (function () {
  var texts = 0;
  function trained() {
    var own = " // " + texts++;
    var ops = {
      push: eval("(function (o, v) { return o.push(v); })" + own),
      pop: eval("(function (o) { return o.pop(); })" + own),
      shift: eval("(function (o) { return o.shift(); })" + own),
      length: eval("(function (o) { return o.length; })" + own),
      count: eval("(function (o) { var n = 0; for (var x of o) n++; return n; })" + own),
    };
    var a = [], sum = 0;
    for (var i = 0; i < 20000; i++) {
      ops.push(a, i); sum += ops.length(a) + ops.count(a) + ops.pop(a); ops.push(a, 1); sum += ops.shift(a);
    }
    if (sum !== 20000 * 3 + 19999 * 10000) throw new Error("the training itself went wrong: " + sum);
    return ops;
  }
  function names(o) { return Object.getOwnPropertyNames(o).join("|"); }
  var makers = {
    "promise given": function () { return Object.setPrototypeOf(Promise.resolve(1), Array.prototype); },
    "promise made": function () { return Reflect.construct(Promise, [function (resolve) { resolve(1); }], Array); },
    "rejected given": function () { var p = Promise.reject(1); p.catch(function () {}); return Object.setPrototypeOf(p, Array.prototype); },
    "pending given": function () { return Object.setPrototypeOf(new Promise(function () {}), Array.prototype); },
    "generator made": function () { function* g() {} g.prototype = Array.prototype; return g(); },
    "object given": function () { return Object.setPrototypeOf({}, Array.prototype); },
  };
  // A fulfilled promise holding one element first, whose state word matches a run's length, and the
  // pushes that leave instead.
  var log = [];
  for (var kind in makers) {
    for (var held of [1, 0, 2]) {
      // What the generic methods do to an object that is no array, `length` read through the
      // prototype is 0, so a push writes element 0 and makes `length` 1, whatever it held.
      var ops = trained(), o = makers[kind]();
      for (var j = 0; j < held; j++) o[j] = "e" + j;
      var seen = [ops.length(o), ops.count(o), ops.push(o, 7), o.length, names(o)];
      ops = trained();
      seen.push(ops.pop(o), o.length, names(o));
      o[0] = "f"; o.length = 1; ops = trained();
      seen.push(ops.shift(o), o.length, names(o), Array.isArray(o));
      var rest = held > 1 ? "1|length" : "length";
      var wanted = [0, 0, 1, 1, held > 1 ? "0|1|length" : "0|length", 7, 0, rest, "f", 0, rest, false];
      if (seen.join() !== wanted.join()) log.push(kind + " holding " + held + ": " + seen.join() + " for " + wanted.join());
    }
  }
  // An array whose layout was built again, a property gone, the prototype away and back, is
  // an array to the same bodies.
  var ops = trained(), plain = [1, 2, 3];
  plain.extra = 1; delete plain.extra;
  Object.setPrototypeOf(plain, Object.prototype); Object.setPrototypeOf(plain, Array.prototype);
  if ([ops.push(plain, 4), ops.length(plain), ops.pop(plain), ops.shift(plain), ops.count(plain)].join() !== "4,4,4,1,2") log.push("an array reshaped: " + plain);
  return log.length ? "array layout failed: " + log.join("; ") : "array layout ok";
})();
