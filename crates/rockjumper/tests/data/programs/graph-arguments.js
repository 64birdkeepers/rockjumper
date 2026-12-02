// `arguments` compiled, read, mapped both ways, unmapped in strict code, forwarded, captured,
// assigned and escaping.
function sumAll() { var s = 0; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
function mapped(a, b) { a = a + 1; arguments[1] = 10; return a + b + arguments[0]; }
function strict(a) { "use strict"; a = 5; return arguments[0] + arguments.length; }
function target(x, y) { return x * 2 + (y | 0); }
function forward(x, y) { return target.apply(this, arguments); }
function arrow(a) { const f = () => arguments[0] + arguments.length; return f() + f(); }
function assign(a) { var before = arguments.length; arguments = [7, 8, 9]; return before + arguments[1]; }
function same(a) { const one = arguments; const two = arguments; return one === two ? 1 : 0; }
function escape() { return arguments; }
function kept(o) { const args = arguments; const n = o.v; return args === arguments ? n : -1; }
let parts = [0, 0, 0, 0, 0, 0, 0, 0, 0];
for (let i = 0; i < 200000; i++) {
  parts[0] += sumAll(i, 1, 2) + sumAll();
  parts[1] += mapped(i, 2);
  parts[2] += strict(i, 3);
  parts[3] += forward(i, 1);
  parts[4] += arrow(i, 9);
  parts[5] += assign(i);
  parts[6] += same(i);
  parts[7] += escape(i, i).length;
  parts[8] += kept(i < 199990 ? { v: 1 } : { w: 0, v: 2 });
}
print("arguments", parts.join(" "));
// A callee that makes an arrow over its arguments, called from a loop that would write it out in
// place, its object is its own caller's words, not the loop's.
function makesArrow(a, b) { return (() => arguments.length + arguments[0])(); }
let inl = 0;
for (let i = 0; i < 200000; i++) inl += makesArrow(i, 2) + makesArrow(1);
print("arguments inlined", inl);
