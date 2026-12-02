// `"…" + object` and `object + "…"` converting the object by `@@toPrimitive`, `valueOf` and
// `toString` in order.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Object.is(v, -0) ? 5 : v !== v ? 3 : Math.round(v * 64) | 0;
  else if (v === undefined) n = 7;
  else if (v === null) n = 11;
  else if (typeof v === "boolean") n = v ? 13 : 17;
  else if (typeof v === "symbol") n = 19;
  else if (typeof v === "function") n = 23;
  else if (typeof v === "object") n = 29;
  else n = String(v).length * 7 + 3;
  t = (t * 31 + n) | 0;
};
const text = (v) => { for (const ch of String(v)) t = (t * 31 + ch.charCodeAt(0)) | 0; };
const attempt = (f) => { try { text(f()); } catch (e) { text(e.constructor.name); } };
const log = [];

class Plain { constructor(n) { this.n = n; } toString() { log.push("toString " + this.n); return "P" + this.n; } }
class WithValueOf { constructor(n) { this.n = n; } valueOf() { log.push("valueOf " + this.n); return this.n; } toString() { log.push("toString " + this.n); return "V" + this.n; } }
class ValueOfObject { constructor(n) { this.n = n; } valueOf() { log.push("valueOf-object"); return {}; } toString() { log.push("toString " + this.n); return "O" + this.n; } }
class ToStringObject { toString() { log.push("toString-object"); return {}; } valueOf() { log.push("valueOf-object"); return {}; } }
class ToStringNumber { toString() { return 42; } }
class ToStringOther { constructor(v) { this.v = v; } toString() { return this.v; } }
class Primitive { constructor(n) { this.n = n; } [Symbol.toPrimitive](hint) { log.push("toPrimitive " + hint); return hint === "default" ? "D" + this.n : hint + this.n; } }
class PrimitiveObject { [Symbol.toPrimitive]() { return {}; } }
class PrimitiveNotCallable { constructor() { this[Symbol.toPrimitive] = 5; } toString() { return "never"; } }
class Getters { get toString() { log.push("get toString"); return () => "G"; } get valueOf() { log.push("get valueOf"); return () => ({}); } }
class Inherits extends Plain {}
class Overrides extends Plain { toString() { return "O" + super.toString(); } }

const cases = [
  (i) => new Plain(i), (i) => new WithValueOf(i), (i) => new ValueOfObject(i), (i) => new Primitive(i), (i) => new Inherits(i), (i) => new Overrides(i),
  (i) => ({ toString() { return "lit" + i; } }), (i) => ({ valueOf() { return "vo" + i; } }), (i) => ({}), (i) => [i, i + 1], (i) => new Date(0), (i) => new Number(i),
  (i) => new String("s" + i), (i) => new Boolean(i & 1), (i) => Object.create(null), (i) => new Error("e" + i), (i) => function () {}, (i) => new Getters(),
  (i) => new Proxy({ toString() { return "px" + i; } }, {}), (i) => new Proxy({}, { get(target, key) { log.push("trap " + String(key)); return key === Symbol.toPrimitive ? undefined : () => "T"; } }),
  (i) => new ToStringNumber(), (i) => new ToStringOther(null), (i) => new ToStringOther(undefined), (i) => new ToStringOther(true), (i) => new ToStringOther(10n), (i) => new ToStringOther(Symbol("s")),
  (i) => new ToStringOther(1.5), (i) => new ToStringObject(), (i) => new PrimitiveObject(), (i) => new PrimitiveNotCallable(), (i) => ({ [Symbol.toStringTag]: "Tag" }),
];

function joinLeft(s, o) { return s + o; }
function joinRight(o, s) { return o + s; }
function templ(o) { return `[${o}]`; }
function compound(s, o) { let x = s; x += o; return x; }

for (let c = 0; c < cases.length; c++) {
  for (let i = 0; i < 400; i++) {
    log.length = 0;
    const o = cases[c](i);
    attempt(() => joinLeft("a", o)); attempt(() => joinRight(o, "b")); attempt(() => templ(o)); attempt(() => compound("c", o));
    if (i % 100 === 0) text(log.join("|"));
  }
}

// One site, many classes, hot, then a class whose toString changes, a prototype that gains
// `valueOf`, `@@toPrimitive`.
const sites = [new Plain(1), new Plain(2), new Inherits(3), new Overrides(4)];
function site(o) { return "k:" + o; }
for (let i = 0; i < 5000; i++) text(site(sites[i & 3]));
log.length = 0;
Plain.prototype.toString = function () { log.push("changed " + this.n); return "changed" + this.n; };
for (let i = 0; i < 3000; i++) text(site(sites[i & 3]));
text(log.length);
Plain.prototype.valueOf = function () { log.push("vo " + this.n); return "vo" + this.n; };
for (let i = 0; i < 3000; i++) text(site(sites[i & 3]));
Plain.prototype[Symbol.toPrimitive] = function (hint) { log.push("tp " + hint); return "tp" + this.n; };
for (let i = 0; i < 3000; i++) text(site(sites[i & 3]));
delete Plain.prototype[Symbol.toPrimitive];
delete Plain.prototype.valueOf;
for (let i = 0; i < 3000; i++) text(site(sites[i & 3]));
Object.prototype.valueOf = function () { return "OBJ"; };
for (let i = 0; i < 3000; i++) text(site(sites[i & 3]));
for (let i = 0; i < 3000; i++) text(site({}));
delete Object.prototype.valueOf;

// A toString that allocates and collects, that throws, that converts another object, that recurses.
class Greedy { toString() { const junk = []; for (let k = 0; k < 40; k++) junk.push({ k, s: "x" + k }); return "g" + junk.length; } }
class Thrower { constructor(n) { this.n = n; } toString() { if (this.n % 5 === 0) throw new RangeError("boom " + this.n); return "t" + this.n; } }
class Nested { constructor(inner) { this.inner = inner; } toString() { return "(" + this.inner + ")"; } }
function viaTry(o) { try { return "<" + o + ">"; } catch (e) { return "caught " + e.message; } }
for (let i = 0; i < 6000; i++) {
  text(viaTry(new Greedy()));
  text(viaTry(new Thrower(i)));
  text(viaTry(new Nested(new Nested(new Plain(i)))));
}
function recurse(o, depth) { return depth === 0 ? "end" : "r" + { toString() { return recurse(o, depth - 1); } }; }
for (let i = 0; i < 3000; i++) text(recurse(null, 5));
const deep = { toString() { return deep2("x") ; } };
function deep2(s) { return s + { toString() { return "inner"; } }; }
for (let i = 0; i < 3000; i++) text("o" + deep);

// The order of evaluation, both operands first, then the left's conversion, then the right's.
const order = [];
const left = { valueOf() { order.push("left valueOf"); return "L"; } };
const right = { valueOf() { order.push("right valueOf"); return "R"; } };
for (let i = 0; i < 2000; i++) { order.length = 0; text(left + right); text(order.join()); }
for (let i = 0; i < 2000; i++) { order.length = 0; text("a" + left); text(left + "b"); text(order.join()); }

// Conversions that are not additions keep their own hint.
const hints = [];
const spy = { [Symbol.toPrimitive](hint) { hints.push(hint); return hint === "number" ? 7 : "s"; } };
for (let i = 0; i < 2000; i++) { hints.length = 0; text(spy + ""); text(+spy); text(`${spy}`); text(String(spy)); text(spy * 2); text(spy == "s"); text(hints.join()); }

// A `valueOf` not `Object.prototype`'s is called and its primitive used, wrappers add as what they
// hold, and the intrinsic `valueOf` goes on to `toString`.
for (let i = 0; i < 2000; i++) {
  text(new Number(i) + 1); text(1 + new Number(i)); text(new Number(i) + new Number(2)); text(new Boolean(i & 1) + 1);
  text(new String("5") + 1); text(({}) + 1); text([i] + 1); text(1 + { toString() { return "ts" + i; } });
  text({ valueOf() { return i * 2; } } + 1); text({ valueOf() { return {}; }, toString() { return "S"; } } + 1);
}
const shared = { n: 3 };
shared.valueOf = Object.prototype.valueOf;
shared.toString = function () { return "shared" + this.n; };
for (let i = 0; i < 2000; i++) { text("a" + shared); text(shared + 1); }

print(t);
