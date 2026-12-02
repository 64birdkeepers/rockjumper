// A `for…of` step whose `next` has died, inlined behind a check of its body, with later steps of
// other bodies and collections between.
var deadCalleesResult = (function () {
  function counting(n) {
    var i = 0;
    return { [Symbol.iterator]() { return this; }, next: function () { i++; return { done: i > n, value: i }; } };
  }
  function doubling(n) {
    var i = 0;
    return { [Symbol.iterator]() { return this; }, next: function () { i++; return { done: i > n, value: 2 * i }; } };
  }
  function walk(it) {
    var s = 0;
    for (var v of it) s += v;
    return s;
  }
  // Short loops and many entries, a collection before each, the body is compiled at an entry,
  // where its step names the `next` of the loop before, dead by then.
  var steps = 0;
  for (var round = 0; round < 400; round++) {
    gc();
    steps += walk(counting(3));
  }
  var late = 0;
  for (var round = 0; round < 40; round++) {
    gc();
    late += walk(round & 1 ? doubling(3) : counting(3));
  }
  var wanted = "2400,360";
  var got = [steps, late].join(",");
  return got === wanted ? "dead callees ok" : "dead callees failed " + got;
})();
