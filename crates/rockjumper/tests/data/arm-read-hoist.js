// What a loop reads through a value in one arm is not read at the loop's entry, where the value may
// be something else.
var armTable = [];
for (var c = 48; c < 58; c++) armTable[c] = c - 48;
function armDigitAt(s, i) { var d = armTable[s.charCodeAt(i)]; return d == null ? -1 : d; }
function armSum(s, bytes) {
  var total = 0, i = s.length;
  while (--i >= 0) total = total * 3 + (bytes ? s[i] & 0xff : armDigitAt(s, i)) | 0;
  return total;
}
function armPick(v, isObject, n) { var t = 0; for (var i = 0; i < n; i++) t = (t + (isObject ? v.x : v)) | 0; return t; }
var armOut = 0, armObjects = [{ x: 3 }, { x: 5, y: 1 }], armNumbers = [7, 2.5e300, -0, 1e-310, 4294967295.5];
for (var r = 0; r < 3000; r++) {
  armOut = (armOut + armSum("1234567890123", false) + armSum([1, 2, 3, 4, 5, 6, 7], true)) | 0;
  armOut = (armOut + armPick(armObjects[r & 1], true, 20) + armPick(armNumbers[r % 5], false, 20)) | 0;
}
var armReadHoistResult = armOut === 2000625704 ? "arm read hoist ok" : "arm read hoist wrong: " + armOut;
