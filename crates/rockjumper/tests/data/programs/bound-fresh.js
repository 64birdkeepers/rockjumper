// `f.bind(x, …)` and calls of a fresh bound function every turn, as a transpiled `for…of` helper
// makes its iterator.
let t = 0;
const mix = (v) => {
  let n;
  if (typeof v === "number") n = Math.round(v * 64) | 0;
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
const attempt = (f) => { try { mix(f()); } catch (e) { text(e.constructor.name); } };

// What `bind` makes, its `length` and `name`, from a target of every layout.
function three(a, b, c) { return a + b + c; }
const named = function () {};
const arrow = (a, b) => a * b;
class Klass { constructor(a) { this.a = a; } method(x) { return this.a + x; } }
for (let i = 0; i < 3000; i++) {
  const b0 = three.bind(null), b1 = three.bind(null, 1), b3 = three.bind(null, 1, 2, 3), b5 = three.bind(null, 1, 2, 3, 4, 5);
  mix(b0.length + b1.length * 2 + b3.length * 4 + b5.length * 8);
  mix(b1(2, 3));
}
for (const f of [three, named, arrow, Klass, Math.max, Array.prototype.push, function* () {}, async () => {}, three.bind(null, 1), Symbol, Proxy, class extends Klass {}]) {
  for (let n = 0; n < 4; n++) {
    const b = f.bind({}, ...new Array(n).fill(0));
    text(b.name); mix(b.length); mix(Object.getPrototypeOf(b) === Object.getPrototypeOf(f)); mix(b.hasOwnProperty("prototype"));
    mix(Object.getOwnPropertyNames(b).join()); mix(typeof b);
  }
}
// A `length` and a `name` that are not what a function is made with.
function changed1() {} Object.defineProperty(changed1, "length", { value: 2.5 });
function changed2() {} Object.defineProperty(changed2, "length", { value: -3 });
function changed3() {} Object.defineProperty(changed3, "length", { value: Infinity });
function changed4() {} Object.defineProperty(changed4, "length", { value: "7" });
function changed5() {} Object.defineProperty(changed5, "length", { get() { return 9; } });
function changed6() {} Object.defineProperty(changed6, "name", { value: 42 });
function changed7() {} Object.defineProperty(changed7, "name", { get() { return "got"; } });
function changed8() {} delete changed8.length; delete changed8.name;
function changed9() {} Object.defineProperty(changed9, "length", { value: 4, writable: true, enumerable: true });
function changed10() {} Object.defineProperty(changed10, "name", { value: Symbol("s") });
function changed11() {} Object.setPrototypeOf(changed11, null);
function changed12() {} Object.setPrototypeOf(changed12, Object.create(Function.prototype));
function changed13() {} changed13.extra = 1; changed13.length;
function changed14() {} Object.defineProperty(changed14, "length", { value: 2 ** 31 });
function changed15() {} Object.defineProperty(changed15, "length", { value: 5 });
for (const f of [changed1, changed2, changed3, changed4, changed5, changed6, changed7, changed8, changed9, changed10, changed11, changed12, changed13, changed14, changed15]) {
  for (let n = 0; n < 3; n++) {
    attempt(() => { const b = f.bind(null, ...new Array(n).fill(1)); text(b.name); return b.length; });
    attempt(() => Object.getPrototypeOf(f.bind(null)) === Object.getPrototypeOf(f));
  }
}
attempt(() => Function.prototype.bind.call(1));
attempt(() => Function.prototype.bind.call({}));
attempt(() => Function.prototype.bind.call(new Proxy(function () {}, {}), null).name);
attempt(() => Function.prototype.bind.call(new Proxy(function () {}, { getPrototypeOf() { return Array.prototype; } }), null).length);
attempt(() => Function.prototype.bind.call(Function.prototype.call, null).name);

// The call, from compiled code, a callee a site has never seen before every time.
function fresh(a) { const f = three.bind(null, 10); return f(a, 1); }
for (let i = 0; i < 4000; i++) mix(fresh(i));
function freshThis(o) { const f = function () { return this.v; }.bind(o); return f(); }
for (let i = 0; i < 4000; i++) mix(freshThis({ v: i }));
const sloppyType = function () { return typeof this; };
const strictType = function () { "use strict"; return typeof this; };
for (let i = 0; i < 3000; i++) {
  mix(sloppyType.bind(5)()); mix(strictType.bind(5)()); mix(sloppyType.bind(undefined)()); mix(strictType.bind(undefined)()); mix(sloppyType.bind("s")()); mix(strictType.bind(null)());
}
// Argument counts, bound ones in front of the caller's, a caller with more, fewer, none.
function count() { return arguments.length * 1000 + (arguments[0] | 0) + (arguments[arguments.length - 1] | 0); }
for (let i = 0; i < 3000; i++) {
  const b = count.bind(null, 1, 2);
  mix(b()); mix(b(3)); mix(b(3, 4, 5, 6, 7, 8, 9, 10)); mix(count.bind(null)()); mix(count.bind(null)(7));
}
// A target that is a native, its identity, its realm, its argument handling.
const push = Array.prototype.push, floor = Math.floor, maxOf = Math.max, toStr = Object.prototype.toString;
for (let i = 0; i < 3000; i++) {
  const a = []; push.bind(a, 1)(2, 3); mix(a.length); mix(floor.bind(null)(i + 0.5)); mix(maxOf.bind(null, 1, i)(3)); text(toStr.bind(a)());
  mix(Number.bind(null)("12")); mix(String.bind(null)(i)); mix(Boolean.bind(null)(0)); mix(parseInt.bind(null)("0x10"));
}
// Chains, a bound function of a bound function, the innermost `this`, every one's arguments, inner
// first.
function order() { return Array.prototype.join.call(arguments, ",") + "|" + String(this); }
for (let i = 0; i < 2000; i++) {
  const inner = order.bind("inner", "a"), middle = inner.bind("middle", "b"), outer = middle.bind("outer", "c");
  text(outer("d")); text(middle("d")); text(inner("d"));
}
let deep = function () { return arguments.length; };
for (let n = 0; n < 40; n++) { deep = deep.bind(n, n); if (n % 7 === 0) mix(deep()); }
mix(deep(1, 2, 3));
let deeper = function () { return "bottom"; };
for (let n = 0; n < 5000; n++) deeper = deeper.bind(null);
attempt(() => deeper());
// `new` on a bound function, a bound class called without `new`, a bound method.
for (let i = 0; i < 2000; i++) { const B = Klass.bind(null, i); mix(new B().a); mix(new B() instanceof Klass); mix(new B() instanceof B); }
attempt(() => Klass.bind(null)());
attempt(() => (class { static x() {} }).bind(null)());
const method = Klass.prototype.method;
for (let i = 0; i < 2000; i++) mix(method.bind(new Klass(i), 1)());
attempt(() => method.bind(null, 1)());
// A target that throws, and one that is not callable any more.
function boom(x) { if (x > 1) throw new RangeError("boom " + x); return x; }
for (let i = 0; i < 2000; i++) { const b = boom.bind(null); mix(b(0)); mix(b(1)); attempt(() => b(2)); }
// A proxy and a callable object as the target.
const proxied = new Proxy(three, { apply(target, self, args) { return target(...args) * 2; } });
for (let i = 0; i < 1500; i++) { const b = proxied.bind(null, 1); mix(b(2, 3)); }
// A loose `for…of` helper, a bound `next` of an iterator, called until done.
function helper(o) {
  let it = typeof Symbol !== "undefined" && o[Symbol.iterator] || o["@@iterator"];
  if (it) return (it = it.call(o)).next.bind(it);
  throw new TypeError("not iterable");
}
function sumOf(o) { let s = 0; for (var step, next = helper(o); !(step = next()).done;) s += +step.value || (step.value && step.value.length) || 1; return s; }
for (let i = 0; i < 3000; i++) { mix(sumOf([1, 2, 3, 4, 5, 6, 7, 8])); mix(sumOf([])); mix(sumOf("abc")); mix(sumOf(new Set([1, 2]))); mix(sumOf(new Map([[1, 2]]))); }
mix(sumOf([1, , 3]));
const iterable = { [Symbol.iterator]() { let n = 0; return { next() { return n < 3 ? { value: n++, done: false } : { done: true }; } }; } };
for (let i = 0; i < 2000; i++) mix(sumOf(iterable));
// The target's own `this`, after the bound function was made, replaced methods and getters on the
// way.
const holder = { n: 1, get() { return this.n; } };
const getter = holder.get.bind(holder);
for (let i = 0; i < 3000; i++) mix(getter());
holder.n = 5; mix(getter());
holder.get = () => 99; mix(getter());
// Garbage, a bound function of a bound function, made and dropped.
let live = [];
for (let i = 0; i < 60000; i++) { const b = three.bind(null, i).bind(null, 1); mix(b(i)); if (i % 5000 === 0) live.push(b); }
mix(live.length); mix(live[3](1));
// A realm's functions, bound here.
if (typeof createRealm === "function" || typeof $262 !== "undefined") {
  const other = typeof $262 !== "undefined" ? $262.createRealm().global : null;
  if (other) { const f = other.eval("(function g(a, b) { return typeof this + a + b; })"); for (let i = 0; i < 1000; i++) mix(f.bind(1, 2)(3)); text(f.bind(null).name); }
}

print(t);
