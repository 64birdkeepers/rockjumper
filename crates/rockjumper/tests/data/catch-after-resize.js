// A `catch` in compiled code first checks the body still holds, as a throwing callee may have
// resized the buffer of a view whose window the compiler took as a constant.
const resizedBuffer = new ArrayBuffer(64, { maxByteLength: 64 });
const resizedView = new Uint8Array(resizedBuffer);
resizedView[40] = 7;
let resizeNow = false;
function resizingThrow() { with ({}) {} if (resizeNow) resizedBuffer.resize(0); throw 1; }
function readInCatch() { try { resizingThrow(); } catch (e) { return resizedView[40]; } }
// Grown past its room, so the bytes move.
const movedBuffer = new ArrayBuffer(1 << 16, { maxByteLength: 1 << 22 });
const movedView = new Uint8Array(movedBuffer);
movedView[8] = 5;
let moveNow = false;
function movingThrow() { with ({}) {} if (moveNow) movedBuffer.resize(1 << 22); throw 1; }
function writeInCatch() { try { movingThrow(); } catch (e) { movedView[(1 << 22) - 1] = 9; return movedView[8]; } }
var catchAfterResizeResult = (function () {
  for (var i = 0; i < 20000; i++) readInCatch();
  for (var i = 0; i < 20000; i++) writeInCatch();
  resizeNow = true;
  moveNow = true;
  var log = [readInCatch() === undefined, writeInCatch() === 5, movedView[(1 << 22) - 1] === 9];
  return log.every(Boolean) ? "catch after resize ok" : "catch after resize failed " + JSON.stringify(log);
})();
