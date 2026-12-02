// Sloppy functions whose parameters `arguments` aliases, every way round, beside strict mode,
// closures, deletes and defaults.
const out = [];
function log(x) { out.push(typeof x === "object" && x !== null ? JSON.stringify(x) : String(x)); }
function f1(a, b) { a = a + 1; return [a, b, arguments[0], arguments[1], arguments.length]; }
function f2(a, b) { arguments[0] = 9; arguments[1] = 8; return [a, b, arguments[0], arguments.length]; }
function f3(a, b, c) { const r = []; for (let i = 0; i < arguments.length; i++) r.push(arguments[i]); a = "x"; r.push(a, arguments[0]); return r; }
function f4(a, a) { a = 5; return [a, arguments[0], arguments[1]]; }
function f5(a, b) { "use strict"; a = 7; arguments[1] = 6; return [a, b, arguments[0], arguments[1]]; }
function f6(a, b) { const g = () => a + b + arguments.length; a = 10; return g(); }
function f7(a) { return function () { return [a, arguments.length, arguments[0]]; }; }
function f8(a, b) { return Array.prototype.slice.call(arguments, 1); }
function f9(a, b) { delete arguments[0]; a = 3; return [a, arguments[0], 0 in arguments, arguments.length]; }
function f10(a, b) { Object.defineProperty(arguments, "0", { value: 42, writable: false }); a = 1; return [a, arguments[0]]; }
function f11(a, b = 2) { a = 5; return [a, arguments[0]]; }
function f12(a, ...rest) { a = 5; return [a, arguments[0], rest]; }
function f13(a, b) { let s = 0; for (let i = 0; i < 100; i++) { a += i; s += arguments[0]; } return [a, s]; }
function f14(a, b) { const args = arguments; a = "changed"; return [args[0], args.length, args.callee === f14]; }
function f15(a, b) { arguments.length = 1; a = 1; return [arguments.length, arguments[1], b]; }
function run(round) {
  log(f1(1, 2)); log(f1(1)); log(f1(1, 2, 3)); log(f1(round));
  log(f2(1, 2)); log(f2(1)); log(f2());
  log(f3(1, 2, 3)); log(f3(1)); log(f3(1, 2, 3, 4, 5));
  log(f4(1, 2)); log(f4(1)); log(f5(1, 2)); log(f6(1, 2)); log(f6(1, 2, 3));
  log(f7(round)()); log(f7(round)(1, 2)); log(f8(1, 2, 3, 4)); log(f9(1, 2)); log(f10(1, 2)); log(f11(1)); log(f11(1, 5));
  log(f12(1, 2, 3)); log(f13(round, 0)); log(f14(round, 2)); log(f15(1, 2));
  const o = { m(a) { a = round; return arguments[0]; } }; log(o.m(1)); log(o.m());
  log(f1.apply(null, [round, 1])); log(f2.call(null, round));
  return out.length;
}
let total = 0;
for (let round = 0; round < 300; round++) total += run(round);
print(out.slice(0, 40).join("\n")); print("mapped-arguments " + total + " " + out.length);
