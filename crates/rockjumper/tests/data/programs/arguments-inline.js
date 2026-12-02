// `arguments` in an inlined callee (`Builder::make_arguments`), read, handed out, iterated, spread,
// sliced and written.
const out = [];
function warm(f, ...rest) { for (let r = 0; r < 20; r++) f(500, ...rest); return f(500, ...rest); }

function count() { return arguments.length; }
function countStrict() { "use strict"; return arguments.length; }
function keep() { return arguments; }
function keepStrict() { "use strict"; return arguments; }
function lengths(n) { let s = 0; for (let i = 0; i < n; i++) s += count() + count(i) + countStrict(i, i, i) + keep(i, 1).length + keepStrict().length; return s; }
out.push(warm(lengths));

function firsts() { return arguments[0] * 2 + arguments[1]; }
function firstsStrict() { "use strict"; return arguments[0] - arguments[2]; }
function elements(n) { let s = 0; for (let i = 0; i < n; i++) s += firsts(i, 3) + firstsStrict(i, 0, 7) + keep(i, 5)[1]; return s; }
out.push(warm(elements));

// One past the arguments, and the prototype's element there.
function third() { return arguments[2]; }
function past(n) { let s = 0; for (let i = 0; i < n; i++) s += third(i, i) === undefined ? 1 : 2; return s; }
out.push(warm(past));
Object.prototype[2] = "proto";
out.push(past(10), third(1, 2));
delete Object.prototype[2];
out.push(past(10));

// The object handed out, read by `callee`, iterated, spread, sliced, written.
let kept = null;
function stash() { kept = arguments; return arguments.length; }
function who() { return arguments.callee === who ? 1 : 0; }
function iterated() { let s = 0; for (const x of arguments) s += x; return s; }
function spreads() { return [...arguments].join("+"); }
function sliced() { return Array.prototype.slice.call(arguments, 1).length; }
function written() { "use strict"; arguments[0] = 9; return arguments[0] + arguments.length; }
function lengthWritten() { arguments.length = 7; return arguments.length; }
function uses(n) {
  let s = 0, t = "";
  for (let i = 0; i < n; i++) { s += stash(i, 2) + who() + iterated(i, 1, 2) + sliced(1, 2, 3) + written(i) + lengthWritten(i); t = spreads(i, "a"); }
  return s + " " + t;
}
out.push(warm(uses), kept.length, kept[0], kept[1], Object.prototype.toString.call(kept));

// `callee` of a strict body and of one with a parameter that is no plain name throws.
function strictCallee() { "use strict"; return arguments.callee; }
function defaulted(a = 1) { return arguments.callee; }
function throwsCallee(n) { let s = 0; for (let i = 0; i < n; i++) { try { strictCallee(i); } catch (error) { s += error instanceof TypeError ? 1 : 0; } try { defaulted(); } catch (error) { s += error instanceof TypeError ? 10 : 0; } } return s; }
out.push(warm(throwsCallee));
function defaultedLength(a = 1) { return arguments.length * 10 + a; }
function defaults(n) { let s = 0; for (let i = 0; i < n; i++) s += defaultedLength() + defaultedLength(i); return s; }
out.push(warm(defaults));

// An array the caller made, read through the callee's `arguments`.
function inner() { return arguments[0][1] + arguments[0].length; }
function arrays(n) { let s = 0; for (let i = 0; i < n; i++) s += inner([i, 4, 5]); return s; }
out.push(warm(arrays));

// A hand-back inside the callee, before the object is made, and while it is taken apart, its
// elements read where the code never ran.
const probe = { k: 1, wide: false };
function late() { "use strict"; const t = probe.k * 2; return t + arguments.length; }
function lates(n) { let s = 0; for (let i = 0; i < n; i++) s += late(i, 2); return s; }
warm(lates);
probe.k = 1.5;
out.push(lates(10), warm(lates));
probe.k = 1;
function live() {
  "use strict";
  const a = arguments;
  const t = a.length + probe.k;
  if (probe.wide) return t + a[0] + a[1] + a[2] + a.length + Object.keys(a).length * 1000 + ":" + Array.prototype.join.call(a, ",") + ";";
  return t;
}
function lives(n) { let s = 0; for (let i = 0; i < n; i++) s += live(i, 10, 100); return s; }
warm(lives);
probe.wide = true;
out.push(lives(10));
probe.wide = false;
probe.k = 2 ** 31 - 1;
out.push(lives(10), warm(lives));
probe.k = 1;
function liveSloppy() { const a = arguments; const t = a.length + probe.k; return probe.wide ? t + a[0] + (a.callee === liveSloppy ? 1000 : 0) + ":" + Array.prototype.join.call(a, ",") + ";" : t; }
function livesSloppy(n) { let s = 0; for (let i = 0; i < n; i++) s += liveSloppy(i, 10); return s; }
warm(livesSloppy);
probe.wide = true;
out.push(livesSloppy(10));
probe.wide = false;

// `f.apply(this, arguments)` in a wrapper, and an `apply` of the callee's own.
function sum3(a, b, c) { return a + b + c; }
let target = sum3;
function wrap() { return target.apply(this, arguments); }
function wrapStrict(f) { "use strict"; return f.apply(this, arguments); }
function wrapped(n) { let s = 0; for (let i = 0; i < n; i++) s += wrap(i, 2, 3) + wrapStrict((f, x) => x * 3, i); return s; }
out.push(warm(wrapped));
target = { apply(self, args) { return args.length * 100; } };
out.push(wrapped(10));
target = function (...xs) { return xs.length; };
out.push(wrapped(10), warm(wrapped));
function method() { return this.k + arguments.length; }
const holder = { k: 50, call() { return method.apply(this, arguments); } };
function methods(n) { let s = 0; for (let i = 0; i < n; i++) s += holder.call(i, i); return s; }
out.push(warm(methods));

// Five arguments and six, a mapped callee, a callee of a callee.
function five(n) { let s = 0; for (let i = 0; i < n; i++) s += count(i, 1, 2, 3, 4) + keep(i, 1, 2, 3, 4)[4]; return s; }
function six(n) { let s = 0; for (let i = 0; i < n; i++) s += count(i, 1, 2, 3, 4, 5) + keep(i, 1, 2, 3, 4, 5)[5]; return s; }
out.push(warm(five), warm(six));
function mapped(a) { a = 5; return arguments[0] + arguments.length; }
function mappeds(n) { let s = 0; for (let i = 0; i < n; i++) s += mapped(i, 1); return s; }
out.push(warm(mappeds));
function outerArgs() { "use strict"; return innerArgs(arguments.length, 7) + arguments[0]; }
function innerArgs() { "use strict"; return arguments[0] * arguments[1]; }
function nestedArgs(n) { let s = 0; for (let i = 0; i < n; i++) s += outerArgs(i, 1, 2); return s; }
out.push(warm(nestedArgs));

print(out.join(" | "));
