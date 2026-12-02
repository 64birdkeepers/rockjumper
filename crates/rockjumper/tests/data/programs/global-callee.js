// Calls of functions named by globals, resolved by name at compile time, in the shapes that decide
// whether the callee is known.
const log = [];

// A call on a branch cold while the body compiles, whose callee is knowable anyway, both arms
// answering as interpreted.
function pickA(n) { return (n * 3) | 0; }
function pickB(n) { return (n * 5) | 0; }
function coldBranch(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) {
    // The second arm is not taken until the body is long since compiled.
    total = (total + (i < turns - 8 ? pickA(i) : pickB(i))) | 0;
  }
  return total;
}
log.push(coldBranch(200000));

// The binding is reassigned after the body that calls it has been compiled. A body that bet on
// the name has to notice, the guard is what stands between a name and the wrong function.
function first(n) { return (n + 1) | 0; }
function second(n) { return (n + 2) | 0; }
var swapped = first;
function callsSwapped(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + swapped(i)) | 0;
  return total;
}
log.push(callsSwapped(200000));
swapped = second;
log.push(callsSwapped(200000));

// The global deleted between compilations, so calling it must throw, assigned rather than declared
// so the delete applies.
globalThis.goesAway = function (n) { return (n | 0) + 3; };
function callsGoesAway(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + goesAway(i)) | 0;
  return total;
}
log.push(callsGoesAway(100000));
delete globalThis.goesAway;
try { callsGoesAway(1); log.push("no throw"); } catch (e) { log.push(e.constructor.name); }
globalThis.goesAway = function (n) { return (n | 0) + 4; };
log.push(callsGoesAway(100000));

// A getter on the global object is a program, and the compiler must not run it, the count says
// how many times it ran, which has to be once per call and no more.
let reads = 0;
Object.defineProperty(globalThis, "computed", {
  configurable: true,
  get() { reads++; return function (n) { return (n | 0) + 6; }; },
});
function callsComputed(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + computed(i)) | 0;
  return total;
}
log.push(callsComputed(20000));
log.push(reads === 20000 ? "once each" : "read " + reads);

// A top-level `let` is not a property of the global object at all, and a body that read one off
// the global object would read the wrong thing or nothing.
let lexical = function (n) { return (n | 0) + 7; };
function callsLexical(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + lexical(i)) | 0;
  return total;
}
log.push(callsLexical(200000));
lexical = function (n) { return (n | 0) + 8; };
log.push(callsLexical(200000));

// A name the global object does not have when the body is compiled, and does have later.
function callsLate(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) total = (total + (typeof late === "function" ? late(i) : 0)) | 0;
  return total;
}
log.push(callsLate(100000));
globalThis.late = function (n) { return (n | 0) + 9; };
log.push(callsLate(100000));

// A global holding something that is not callable, reached on a branch the body did not take
// while it was compiled.
var notAFunction = 12;
function callsMaybe(turns, call) {
  let total = 0;
  for (let i = 0; i < turns; i++) {
    if (call) { total = (total + notAFunction(i)) | 0; } else { total = (total + notAFunction) | 0; }
  }
  return total;
}
log.push(callsMaybe(100000, false));
try { callsMaybe(1, true); log.push("no throw"); } catch (e) { log.push(e.constructor.name); }

print("global-callee " + log.join(","));
