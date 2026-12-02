// Function declarations inlined where nothing writes their binding, and each way a binding can be
// written, nested, by `var`, `eval` or pattern.
var fixedFunctionsResult = (function () {
  function make(k) {
    function scale(x) { return x * k; }
    function twice(x) { return scale(x) + scale(x); }
    return function run(n) { let s = 0; for (let i = 0; i < n; i++) s += twice(i); return s; };
  }
  function makeWritten(k) {
    function swapped(x) { return x * k; }
    function twice(x) { return swapped(x) + swapped(x); }
    function swap() { swapped = function (x) { return x - k; }; }
    return { run(n) { let s = 0; for (let i = 0; i < n; i++) s += twice(i); return s; }, swap };
  }
  function makeVar() {
    function step(x) { return x + 1; }
    const first = step(0);
    var step = function (x) { return x + 2; };
    return function (n) { let s = first; for (let i = 0; i < n; i++) s += step(i); return s; };
  }
  function makeDestructured(other) {
    function step(x) { return x + 1; }
    const run = (n) => { let s = 0; for (let i = 0; i < n; i++) s += step(i); return s; };
    return { run, set() { [step] = [other]; } };
  }
  function makeEval() {
    function step(x) { return x + 1; }
    const run = (n) => { let s = 0; for (let i = 0; i < n; i++) s += step(i); return s; };
    return { run, set() { eval("step = function (x) { return x + 5; }"); } };
  }
  function cases() {
    const fixed = make(3)(40);
    const written = makeWritten(3);
    const before = written.run(40);
    written.swap();
    const after = written.run(40);
    const declared = makeVar()(40);
    const pattern = makeDestructured((x) => x * 10);
    const unpatterned = pattern.run(40);
    pattern.set();
    const patterned = pattern.run(40);
    const evaluated = makeEval();
    const unevaluated = evaluated.run(40);
    evaluated.set();
    const reevaluated = evaluated.run(40);
    return [fixed, before, after, declared, unpatterned, patterned, unevaluated, reevaluated].join();
  }
  const reference = cases();
  let same = true;
  for (let i = 0; i < 3000 && same; i++) same = cases() === reference;
  return same && reference === "4680,4680,1320,861,820,7800,820,980" ? "fixed functions ok" : "fixed functions failed " + cases() + " against " + reference;
})();
