// Object literals of methods made with their whole layout at once, `super`, `eval`, async and
// generator methods, duplicates and `__proto__`.
const out = [];
const base = { greet() { return "base"; } };
function make(i) {
  const o = {
    a() { return i; },
    b: i * 2,
    greet() { return "derived+" + super.greet(); },
    a2() { return this.b + 1; },
    async am() { return 1; },
    *gen() { yield i; },
    async *ag() { yield i; },
    cd: 5,
  };
  return o;
}
function lit2(i) { return { m() { return i; }, m: i, n: 1, n() { return 2; } }; }
function lit3(i) { return { __proto__() { return 7; }, x() { return i; } }; }
function lit4(i) { return { x() { return i; }, get y() { return 3; } }; }
function lit5(i) { return { f() { return eval("i + 1"); } }; }
function lit6(i) { return { m() { return super.toString === Object.prototype.toString; }, k: 1 }; }
for (let i = 0; i < 3000; i++) {
  const o = make(i);
  Object.setPrototypeOf(o, base);
  const l2 = lit2(i), l3 = lit3(i), l4 = lit4(i), l5 = lit5(i), l6 = lit6(i);
  if (i % 1000 === 0 || i === 2999) {
    out.push([o.a(), o.b, o.greet(), o.a2(), o.cd, o.a.name, o.greet.name, o.am.name, o.gen.name, o.ag.name, typeof o.a.prototype, typeof o.gen.prototype,
      Object.keys(o).join(","), JSON.stringify(Object.getOwnPropertyDescriptor(o, "a").writable), [...o.gen()].join(),
      l2.m, typeof l2.n, l2.n(), Object.keys(l2).join(","),
      typeof l3.__proto__, Object.getPrototypeOf(l3) === Object.prototype, l3.__proto__(), Object.keys(l3).join(","),
      l4.x(), l4.y, Object.keys(l4).join(","), l5.f(), l6.m(), l6.k].join(" "));
  }
  try { new o.a(); out.push("constructed?!"); } catch (e) { if (i === 0) out.push(e.constructor.name); }
}
var literalMethodsResult = out.join(" | ");
