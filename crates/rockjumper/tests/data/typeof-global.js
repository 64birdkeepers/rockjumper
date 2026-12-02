// `typeof` of globals nothing declares, in a body compiled while they are missing, one that appears
// later, one that is a getter, both deleted again, and a script `let` read in its dead zone.
function probe() { return typeof notYetThere + ":" + typeof Symbol + ":" + typeof alsoMissing; }
var seen = {};
for (var i = 0; i < 400; i++) {
  if (i === 200) globalThis.notYetThere = 1;
  if (i === 300) Object.defineProperty(globalThis, "alsoMissing", { get() { return "x"; }, configurable: true });
  if (i === 350) { delete globalThis.notYetThere; delete globalThis.alsoMissing; }
  var r = probe();
  seen[r] = (seen[r] || 0) + 1;
}
function tdz() { return typeof later; }
var dead;
try { tdz(); } catch (e) { dead = e.constructor.name; }
let later = 5;
Object.keys(seen).map(function (k) { return k + "=" + seen[k]; }).join(" ") + " | " + dead + " | " + tdz();
