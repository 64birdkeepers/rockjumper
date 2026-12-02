// `a.join(s)` from compiled code as the method answers, narrow, wide and rope parts and separators,
// numbers, holes and few or many parts.
var arrayJoinResult = (function () {
  var cards = ["\u{1f0a1}", "\u{1f0b2}", "\u{1f0c3}", "\u{1f0d4}", "\u{1f0a5}"];
  var words = ["alpha", "beta", "gamma", "delta"];
  var many = []; for (var k = 0; k < 20; k++) many.push("w" + k);
  var low = "\u00e9\u00e8\u{1f600}".slice(0, 2);
  var rope = ""; for (var r = 0; r < 40; r++) rope += "r" + r;
  var mixed = ["a", 1, null, undefined, 2.5, "b"];
  var holey = ["x", , "z"];
  var calls = 0;
  var noisy = { toString: function () { calls++; return "N"; } };
  var glue = { toString: function () { calls++; return "+"; } };
  var like = { length: 3, 0: "p", 1: "q", 2: "r" };
  var self = ["s"]; self.push(self);
  function join(a, s) { return a.join(s); }
  function joinNone(a) { return a.join(); }
  var seen;
  for (var i = 0; i < 20000; i++) {
    seen = [join(cards, ""), join(words, ", "), joinNone(words), join(words, ""), join(many, "|"), join([low, low, "e"], ""),
      join([rope, "!", rope.slice(3, 9)], "-"), join(["a", "b"], rope.slice(0, 4)), join(["only"], "-"), join([], "-"),
      join(["", "x"], ""), join(mixed, "/"), join(holey, "."), join(["a", noisy], "~"), join(words, glue),
      Array.prototype.join.call(like, ":"), join(self, ","), joinNone([1, 2, 3])];
  }
  var manyJoined = "w0"; for (var m = 1; m < 20; m++) manyJoined += "|w" + m;
  var wanted = JSON.stringify(["\u{1f0a1}\u{1f0b2}\u{1f0c3}\u{1f0d4}\u{1f0a5}", "alpha, beta, gamma, delta", "alpha,beta,gamma,delta",
    "alphabetagammadelta", manyJoined, "\u00e9\u00e8\u00e9\u00e8e", rope + "-!-" + rope.slice(3, 9), "a" + rope.slice(0, 4) + "b", "only", "",
    "x", "a/1///2.5/b", "x..z", "a~N", "alpha+beta+gamma+delta", "p:q:r", "s,", "1,2,3"]);
  var result = JSON.stringify(seen);
  return result === wanted && calls === 40000 ? "array join ok" : "array join failed " + calls + " " + result;
})();
