// Instructions compiled as engine calls, templates, regexp literals, `for…in`, `delete`, `super.x`
// and tagged templates.
"use strict";
class Base { greet() { return "base"; } get kind() { return "k" + this.n; } }
class Derived extends Base { constructor(n) { super(); this.n = n; } greet() { return super.greet() + ":" + super.kind; } }
function tag(strings, ...values) { return strings.raw.length + values.length; }
function work(i) {
  let s = `${i}`.length + `a${i}b`.length + `${i}-${i + 1}-${i + 2}-${i + 3}-${i + 4}-${i + 5}`.length;
  const re = /o(\d+)/g; re.lastIndex = 0;
  s += re.test("foo" + i) ? re.lastIndex : 0;
  const o = { a: 1, b: 2, c: 3, [`k${i & 3}`]: 4 };
  for (const k in o) { if (k === "b") delete o.c; s += k.length; }
  const p = { x: 1, y: 2 }; delete p["x"]; s += Object.keys(p).length;
  try { delete Object.freeze({ z: 1 }).z; } catch (e) { s += 5; }
  s += new Derived(i & 7).greet().length + tag`x${i}y${i}z`;
  const arr = [0, ...[1, 2, 3], ...new Set([i, i + 1])];
  return s + arr.length;
}
let t = 0;
for (let i = 0; i < 20000; i++) t += work(i);
print(t);
