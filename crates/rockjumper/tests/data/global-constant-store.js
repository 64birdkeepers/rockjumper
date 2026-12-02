// A global written the same value again from compiled code, a check and no write, and other values,
// `-0`, `NaN` and read-only globals.
var constantFlag, constantNumber, constantZero, constantObject;
var globalConstantStoreResult = (function () {
  var log = [];
  var object = { a: 1 };
  function setFlag(v) { constantFlag = v; }
  function setNumber(v) { constantNumber = v; }
  function setZero(v) { constantZero = v; }
  function setObject(v) { constantObject = v; }
  function readFlag() { return constantFlag; }
  for (var i = 0; i < 20000; i++) { setFlag(true); setNumber(7); setZero(0); setObject(object); }
  log.push(readFlag() === true, constantNumber === 7, 1 / constantZero === Infinity, constantObject === object);
  setFlag(false);
  log.push(readFlag() === false);
  for (var i = 0; i < 20000; i++) setFlag(i % 3 === 0);
  log.push(readFlag() === (19999 % 3 === 0));
  setNumber(7.5);
  log.push(constantNumber === 7.5);
  setZero(-0);
  log.push(1 / constantZero === -Infinity);
  for (var i = 0; i < 20000; i++) setNumber(NaN);
  log.push(constantNumber !== constantNumber);
  setObject({ a: 2 });
  log.push(constantObject !== object && constantObject.a === 2);
  var threw = 0;
  function strictUndefined() { "use strict"; undefined = undefined; }
  for (var i = 0; i < 20000; i++) { try { strictUndefined(); } catch (e) { if (e instanceof TypeError) threw++; } }
  log.push(threw === 20000);
  function sloppyNaN() { NaN = NaN; }
  for (var i = 0; i < 20000; i++) sloppyNaN();
  log.push(NaN !== NaN);
  return log.every(Boolean) ? "global constant store ok" : "global constant store failed " + JSON.stringify(log);
})();
