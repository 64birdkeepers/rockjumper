// Calls of bound functions (`Builder::unwrap_bound_call`), nested, leaving part way, a second bound
// function, built-ins and classes.
(function () {
  const out = [];
  // A fresh function of its own body for each case, `calls(f, n)` calls `f(i)` n times and
  // answers the last answer and the sum of the numeric ones.
  const site = () => new Function("f", "n", "let last, s = 0; for (let i = 0; i < n; i++) { last = f(i); if (typeof last === 'number') s += last; } return [last, s];");
  function run(f, rounds, n) {
    const calls = site();
    let answer;
    for (let r = 0; r < rounds; r++) answer = calls(f, n);
    return String(answer[0]).replace(/\[object [A-Za-z]+\]/, "[obj]") + "/" + answer[1];
  }

  function f3(a, b, c) { return a + b + (c | 0); }
  const one = f3.bind(null, 1);
  const two = one.bind({ ignored: true }, 2);
  out.push(run(one, 20, 1000), run(two, 20, 1000));
  // Inner bound arguments first, and the innermost `this`.
  const joined = function (a, b, c) { return this.tag + ":" + a + "-" + b + "-" + c; }
    .bind({ tag: "inner" }, "x").bind({ tag: "outer" }, "y");
  out.push(run(joined, 20, 1000));

  // Integers, then doubles, then strings, then objects with `valueOf`, the target's arithmetic
  // leaves its compiled code, from inside the call written out in place.
  const mixedSite = site();
  const shifted = (x) => f3.bind(null, x, 1);
  let mixed = [];
  for (let r = 0; r < 20; r++) mixed = mixedSite(shifted(2), 1000);
  const bound = shifted(2);
  out.push(mixedSite(bound, 1000)[1], mixedSite(f3.bind(null, 0.5, 1), 100)[1]);
  const once = site();
  const viaInt = f3.bind(null, 2, 1);
  for (let r = 0; r < 20; r++) once(viaInt, 1000);
  out.push(once(viaInt, 10)[1]);
  // The same bound function, its caller's argument an integer and then not, the hand-back is
  // from inside the target, into a frame whose stack holds the target and the bound argument.
  const deep = new Function("f", "n", "x", "let s = 0, last; for (let i = 0; i < n; i++) { last = f(x, i); s = s + last; } return [last, s];");
  const addOne = f3.bind(null, 1);
  for (let r = 0; r < 20; r++) deep(addOne, 1000, 2);
  out.push(deep(addOne, 10, 2).join("/"), deep(addOne, 10, 2.5).join("/"), deep(addOne, 10, "s").join("/"),
    deep(addOne, 10, { valueOf() { return 4; } }).join("/"), deep(addOne, 10, 2 ** 31 - 1).join("/"));
  // And after a write the target made, the hand-back resumes inside it, not at the call.
  const counter = { n: 0 };
  const counted = function (a, b, c) { counter.n++; return a + b + (c | 0); }.bind(null, 1);
  const deeper = new Function("f", "n", "x", "let s = 0, last; for (let i = 0; i < n; i++) { last = f(x, i); s = s + last; } return [last, s];");
  for (let r = 0; r < 20; r++) deeper(counted, 1000, 2);
  out.push(deeper(counted, 10, 2 ** 31 - 1).join("/"), deeper(counted, 10, 2).join("/"), counter.n);
  const strings = f3.bind(null, "s", 1);
  out.push(run(strings, 20, 1000));
  const valued = f3.bind(null, { valueOf() { return 4; } }, 1);
  out.push(run(valued, 20, 1000));

  // `this` as bound, in a sloppy and a strict target, an object and a primitive.
  function sloppyThis(k) { return typeof this + ":" + (this === undefined ? "u" : this.v === undefined ? String(this) : this.v) + k; }
  function strictThis(k) { "use strict"; return typeof this + ":" + String(this) + k; }
  for (const bound of [
    sloppyThis.bind({ v: 7 }), sloppyThis.bind(5), sloppyThis.bind(null), sloppyThis.bind(undefined),
    strictThis.bind(5), strictThis.bind(null), strictThis.bind("x"), strictThis.bind(undefined),
  ]) out.push(run(bound, 20, 300));

  // One site, a bound function of one target, then a second bound function, then the first.
  const plus = f3.bind(null, 100), minus = function (a, b) { return a - b; }.bind(null, 100);
  const either = site();
  let a1, a2, a3;
  for (let r = 0; r < 20; r++) a1 = either(plus, 1000);
  a2 = either(minus, 1000);
  a3 = either(plus, 100);
  out.push(a1[1], a2[1], a3[1]);

  // A bound built-in, a bound arrow, `arguments` in the target, many bound arguments.
  function count() { return arguments.length * 100 + arguments[arguments.length - 1] + arguments[0]; }
  out.push(
    run(Math.max.bind(null, 500), 20, 1000),
    run(((a) => a * 2).bind({ no: 1 }), 20, 1000),
    run(count.bind(null, 7, 2, 3), 20, 1000),
    run(count.bind(null, ...Array.from({ length: 20 }, (_, k) => k + 1)), 20, 1000),
  );

  // A bound class, called it throws, constructed it makes an instance of the class.
  class Point { constructor(x, y) { this.x = x; this.y = y; } }
  const atOne = Point.bind(null, 1);
  const throws = new Function("f", "n", "let t = 0; for (let i = 0; i < n; i++) { try { f(i); } catch (e) { t += e instanceof TypeError ? 1 : 100; } } return t;");
  let thrown = 0;
  for (let r = 0; r < 20; r++) thrown += throws(atOne, 200);
  let sum = 0;
  for (let i = 0; i < 5000; i++) {
    const p = new atOne(i);
    sum += p.x + p.y + (p instanceof Point ? 1 : 0);
  }
  out.push(thrown, sum);

  // A bound generator, and a target that throws, the frames the error names.
  function* upTo(base, n) { for (let i = 0; i < n; i++) yield base + i; }
  out.push(run(upTo.bind(null, 10), 20, 300));
  function fails(a, b) { if (b === 999 && a === 2) throw new Error("at " + a + b); return a + b; }
  const callsFails = site();
  for (let r = 0; r < 20; r++) callsFails(fails.bind(null, 1), 1000);
  try { callsFails(fails.bind(null, 2), 1000); } catch (error) {
    out.push(error.message, error.stack.split("\n").slice(1, 3).map((line) => line.trim().split(" ")[1]).join(","));
  }
  const failsOne = fails.bind(null, 2);
  const callsOne = site();
  for (let r = 0; r < 20; r++) callsOne(failsOne, 900);
  try { callsOne(failsOne, 1000); } catch (error) {
    out.push(error.message, error.stack.split("\n").slice(1, 3).map((line) => line.trim().split(" ")[1]).join(","));
  }

  // Bound functions made fresh in a loop, each called a few times, and collected.
  let fresh = 0;
  const freshSite = site();
  for (let i = 0; i < 3000; i++) fresh += freshSite(f3.bind(null, { valueOf() { return i; } }, ""), 3)[0].length;
  out.push(fresh);

  print(out.join(" | "));
})();
