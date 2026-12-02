// A chain of `===` against canonical strings on one value, each compare reading the one probe of
// the value, then values of every kind and strings made each way.
var canonicalChainResult = (function () {
  var log = [];
  function kind(t) {
    switch (t) {
      case "/CharString": return 1;
      case "/Subrs": return 2;
      case "/BlueValues": return 3;
      case "/OtherBlues": return 4;
      case "/FamilyOtherBlues": return 5;
      case "été": return 6;
      case "": return 7;
    }
    return 0;
  }
  // Two values in one body, each with its own probe.
  function either(a, b) {
    return (a === "/Subrs" || b === "/StdHW") ? (a === "/BlueValues" ? 3 : 1) : (b === "/Subrs" ? 2 : 0);
  }
  function made(text) {
    var out = "";
    for (var k = 0; k < text.length; k++) out += text[k];
    return out;
  }
  var canonical = ["/CharString", "/Subrs", "/BlueValues", "/OtherBlues", "/FamilyOtherBlues", "été", ""];
  var fresh = canonical.map(made);
  // Of a compare's length, not its content, and of no compare's length.
  var near = ["/CharStrinG", "/Subrz", "/BlueValueS", "/OtherBlueZ", "/FamilyOtherBlueZ", "étè", "x"].map(made);
  var far = ["/CharStrings", "/Sub", "/Blue", "Other", "/Family", "ét", "  "].map(made);
  var others = [1, 0, -1, 6, 2.5, NaN, null, undefined, true, false, {}, [], Symbol("s"), 10n, function () {}];
  var want = "1,2,3,4,5,6,7";
  var none = "0,0,0,0,0,0,0";
  for (var round = 0; round < 3000; round++) {
    var got = [], gotFresh = [], gotNear = [], gotFar = [], gotOthers = 0;
    for (var k = 0; k < canonical.length; k++) {
      got.push(kind(canonical[k]));
      gotFresh.push(kind(fresh[k]));
      gotNear.push(kind(near[k]));
      gotFar.push(kind(far[k]));
    }
    for (var k = 0; k < others.length; k++) gotOthers += kind(others[k]);
    if (got.join() !== want || gotFresh.join() !== want || gotNear.join() !== none ||
        gotFar.join() !== none || gotOthers !== 0) {
      log.push("round " + round + ": " + [got, gotFresh, gotNear, gotFar, gotOthers].join(" | "));
      break;
    }
  }
  var pairs = 0;
  for (var round = 0; round < 20000; round++) {
    pairs += either(fresh[1], "/x") === 1 ? 1 : 0;
    pairs += either("/x", made("/StdHW")) === 1 ? 1 : 0;
    pairs += either(fresh[2], made("/StdHW")) === 3 ? 1 : 0;
    pairs += either(fresh[0], fresh[1]) === 2 ? 1 : 0;
    pairs += either(fresh[0], fresh[0]) === 0 ? 1 : 0;
  }
  log.push(pairs === 100000 || "pairs " + pairs);
  // A string made canonical after its compares were made still answers as it did.
  var late = made("/OtherBlues"), holder = {};
  holder[late] = 1;
  var lateHits = 0;
  for (var round = 0; round < 20000; round++) lateHits += kind(late) === 4 ? 1 : 0;
  log.push(lateHits === 20000 || "late " + lateHits);
  return log.every(function (entry) { return entry === true; }) ? "canonical chain ok" : "canonical chain failed " + JSON.stringify(log);
})();
