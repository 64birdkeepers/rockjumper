// A call site meeting a fresh closure every turn, resolved by its code's record while taking the
// closure's own state.
const log = [];

// A fresh arrow per turn, each closing over a different `this` and a different scope.
class Counter {
  constructor(base) { this.base = base; }
  run(turns) {
    let total = 0;
    for (let i = 0; i < turns; i++) {
      const step = (x) => this.base + x + i;
      total = (total + step(1)) | 0;
    }
    return total;
  }
}
log.push(new Counter(10).run(200000), new Counter(-3).run(200000));

// Two receivers alternating at one site, so the same code's arrows carry two different `this`.
function alternate(a, b, turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) {
    total = (total + (i % 2 === 0 ? a : b).run(2)) | 0;
  }
  return total;
}
log.push(alternate(new Counter(1), new Counter(1000), 100000));

// A fresh function expression per turn, closing over a fresh block scope each time.
function scoped(turns) {
  let total = 0;
  for (let i = 0; i < turns; i++) {
    const held = i * 2;
    const f = function (x) { return held + x; };
    total = (total + f(1)) | 0;
  }
  return total;
}
log.push(scoped(300000));

// An arrow that reads `new.target`, which is the enclosing function's and is `undefined` here,
// and one made inside a constructor, where it is the class.
let targets = 0;
function outer() {
  const peek = () => new.target;
  return peek();
}
class Made { constructor() { const peek = () => new.target; this.seen = peek(); } }
for (let i = 0; i < 100000; i++) {
  if (outer() === undefined) targets++;
  if (new Made().seen === Made) targets++;
}
log.push(targets);

// An arrow that names `arguments`, it means the enclosing function's, not the call's, and a fresh
// one per turn must read the enclosing activation it was actually built in.
function withArguments(a, b) {
  const peek = () => arguments.length + a;
  return peek();
}
let args = 0;
for (let i = 0; i < 200000; i++) {
  args = (args + withArguments(i, i) + withArguments(i)) | 0;
}
log.push(args);

// A factory site that really does see a new closure every time and never repeats, its four ways
// fill and then it must stop trying to file more.
function factory(i) { return (x) => x + i; }
let made = 0;
for (let i = 0; i < 300000; i++) {
  made = (made + factory(i)(1)) | 0;
}
log.push(made);

print("fresh-closures " + log.join(","));
