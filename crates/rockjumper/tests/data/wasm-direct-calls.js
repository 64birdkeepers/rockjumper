// Exported Wasm functions entered directly from compiled code (`Op::CallWasm`), conversions, traps,
// throwing imports and overflow.
var wasmDirectBytes = new Uint8Array([0,97,115,109,1,0,0,0,1,23,5,96,1,127,1,127,96,1,127,0,96,0,1,127,96,0,0,96,2,127,124,1,124,2,24,2,3,101,110,118,2,99,98,0,0,3,101,110,118,7,116,104,114,111,119,101,114,0,1,3,9,8,2,3,4,0,0,0,0,1,6,6,1,127,1,65,0,11,7,68,8,4,115,116,101,112,0,2,5,114,101,115,101,116,0,3,3,97,100,100,0,4,4,98,111,111,109,0,5,9,118,105,97,73,109,112,111,114,116,0,6,8,116,104,114,111,119,105,110,103,0,7,3,114,101,99,0,8,7,110,111,116,104,105,110,103,0,9,10,99,8,15,0,35,0,65,1,106,36,0,35,0,65,184,23,72,11,6,0,65,0,36,0,11,8,0,32,0,183,32,1,160,11,13,0,32,0,65,7,70,4,64,0,11,32,0,11,6,0,32,0,16,0,11,19,0,32,0,65,5,70,4,64,32,0,16,1,11,32,0,65,2,108,11,21,0,32,0,69,4,127,65,0,5,65,1,32,0,65,1,107,16,8,106,11,11,2,0,11]);
var wasmDirectResult = (function () {
  const thrown = new Error("from the import");
  let callbacks = 0;
  const env = {
    cb(x) { callbacks++; const held = { x, more: [x, x + 1] }; return e.add(held.more[1], 0.5) | 0; },
    thrower(x) { throw thrown; },
  };
  const e = new WebAssembly.Instance(new WebAssembly.Module(wasmDirectBytes), { env }).exports;
  const failures = [];
  const check = (what, got, want) => { if (!Object.is(got, want)) failures.push(what + ": " + got + " != " + want); };

  // The lazy binding, the arrow once, the export ever after.
  const Module = {};
  Module._step = () => (Module._step = e.step)();
  function scheduleIter() { return Module._step(); }
  function steps() { e.reset(); let n = 0; while (scheduleIter()) n++; return n; }
  for (let round = 0; round < 20; round++) check("steps", steps(), 2999);

  function adds(count, scale) { let s = 0; for (let i = 0; i < count; i++) s = e.add(i, s * scale); return s; }
  for (let round = 0; round < 20; round++) check("adds", adds(1000, 0.5), 1996);
  // Arguments the bets did not see, ToInt32 and ToNumber as the export's wrapper makes them.
  function addOdd(a, b) { return e.add(a, b); }
  for (let i = 0; i < 300; i++) addOdd(i, 1.5);
  check("add 3.5", addOdd(3.5, 1), 4);
  check("add -1.5e10", addOdd(-1.5e10, 0), -2115098112);
  check("add string", addOdd("7", "0.25"), 7.25);
  check("add undefined", addOdd(1, undefined), NaN);
  check("add object", addOdd({ valueOf() { return 2; } }, 0), 2);

  function booms(count) {
    let sum = 0, caught = 0;
    for (let i = 0; i < count; i++) {
      try { sum += e.boom(i % 10); } catch (error) {
        if (!(error instanceof WebAssembly.RuntimeError)) throw error;
        caught++;
      }
    }
    return sum + "/" + caught;
  }
  for (let round = 0; round < 10; round++) check("booms", booms(100), "380/10");

  function viaImports(count) { let s = 0; for (let i = 0; i < count; i++) s += e.viaImport(i); return s; }
  for (let round = 0; round < 10; round++) check("viaImports", viaImports(100), 5050);
  check("callbacks", callbacks, 1000);

  function throwings(count) {
    let s = 0, caught = 0;
    for (let i = 0; i < count; i++) {
      try { s += e.throwing(i % 10); } catch (error) { if (error !== thrown) throw error; caught++; }
    }
    return s + "/" + caught;
  }
  for (let round = 0; round < 10; round++) check("throwings", throwings(100), "800/10");

  function recs(n) { return e.rec(n); }
  for (let i = 0; i < 300; i++) check("rec", recs(i % 50), i % 50);
  let overflowed = "no";
  try { recs(1e7); } catch (error) { overflowed = error instanceof RangeError ? "RangeError" : String(error); }
  check("overflow", overflowed, "RangeError");
  check("rec after", recs(100), 100);

  function nothings() { let last; for (let i = 0; i < 200; i++) last = e.nothing(i); return last; }
  check("nothing", nothings(), undefined);

  return failures.length ? failures.join("; ") : "wasm direct ok";
})();
