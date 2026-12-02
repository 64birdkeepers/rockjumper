// `x == false` and `x != true` compared by bits for booleans in compiled code, then numbers,
// strings, objects and nullish values.
var looseBooleanResult = (function () {
  function flag(i) { return (i & 1) == 1; }
  function isOff(x) { return x == false; }
  function notOn(x) { return x != true; }
  var off = 0;
  for (var i = 0; i < 20000; i++) {
    var b = flag(i);
    if (isOff(b)) off++;
    if (notOn(b)) off++;
  }
  var seen = [off, isOff(0), isOff(""), isOff([]), isOff("0"), isOff(null), isOff(undefined), isOff(1),
    notOn(1), notOn("1"), notOn(2), notOn({ valueOf: function () { return 1; } })];
  for (var j = 0; j < 20000; j++) if (isOff(flag(j))) off++;
  seen.push(off);
  var wanted = JSON.stringify([20000, true, true, true, true, false, false, false, false, false, true, false, 30000]);
  return JSON.stringify(seen) === wanted ? "loose boolean ok" : "loose boolean failed " + JSON.stringify(seen);
})();
