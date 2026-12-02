// One element read meeting a typed view and dense runs, as a hash block does, and later kinds
// that lose the bet.
var viewOrRunResult = (function () {
  var words = new Uint32Array([1, 2, 0xffffffff, 4]);
  var ints = [5, 6, 7, 8];
  var doubles = [0.5, 1.5, 2.5, 3.5];
  function at(w, i) { return w[i]; }
  function sum(w) { var s = 0; for (var i = 0; i < 4; i++) s += at(w, i); return s; }
  var total = 0;
  for (var round = 0; round < 20000; round++) {
    total += sum(words) + sum(ints) + sum(round & 1 ? doubles : ints);
  }
  var late = [at(new Float64Array([9.5]), 0), at([1, , 3], 1), at({ 0: "zero" }, 0), at("str", 1), at(words, 7), at(ints, -1)];
  var wanted = 20000 * (4294967302 + 26) + 10000 * 8 + 10000 * 26;
  if (total !== wanted) return "view or run failed " + total + " " + wanted;
  return JSON.stringify(late.map(String)) === '["9.5","undefined","zero","t","undefined","undefined"]' ? "view or run ok" : "view or run failed " + JSON.stringify(late.map(String));
})();
