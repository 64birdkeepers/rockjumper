// `then`, `catch` and `Promise.resolve` done by compiled code for the realm's own promises, and
// everything left to the method.
const log = [];
const out = [];
let warming = false;
const note = (text) => { if (!warming) log.push(text); };
function repeat(f) { warming = true; for (let r = 0; r < 3000; r++) f(r); warming = false; }
function warm(f, ...rest) { repeat(() => f(...rest)); return f(...rest); }

// The plain case, the order reactions run in, through then, catch and resolve.
function plain(tag) {
  const p = Promise.resolve(tag);
  p.then((v) => note("then1 " + v)).then((v) => note("then2 " + v));
  p.catch((e) => note("never " + e));
  Promise.reject(tag + "!").catch((e) => note("caught " + e)).then((v) => note("after " + v));
  Promise.resolve(Promise.resolve(tag + "?")).then((v) => note("nested " + v));
  return p;
}
repeat(() => plain("w"));
plain("a");

// A call with fewer handlers than two, and with ones that are no functions.
function odd(p) { return [p.then(), p.then(1), p.then(undefined, 2), p.then(null, null), p.catch(), p.catch(3)].map((q) => q instanceof Promise); }
out.push(warm(odd, Promise.resolve(1)).join(), odd(Promise.reject(2).catch(() => {})).join());
Promise.resolve(5).then(7).then((v) => note("passed " + v));
Promise.reject(6).then(8).catch((e) => note("rejected " + e));

// A receiver that is no promise, the method's own TypeError, with its message.
function onNonPromise(r) { try { return Promise.prototype.then.call(r, () => 1); } catch (e) { return e.constructor.name + ": " + e.message; } }
function catchOnNonPromise(r) { try { return Promise.prototype.catch.call(r, () => 1); } catch (e) { return e.constructor.name + ": " + e.message; } }
const thenCall = (p, f) => p.then(f);
const catchCall = (p, f) => p.catch(f);
const identity = (v) => v;
repeat((i) => { thenCall(Promise.resolve(i), identity); catchCall(Promise.resolve(i), identity); });
function viaCall(p) { return Promise.prototype.then.call(p, identity); }
repeat((i) => viaCall(Promise.resolve(i)));
out.push(onNonPromise({}), onNonPromise(3), onNonPromise(undefined), catchOnNonPromise({ then(a, b) { return "custom:" + typeof a + typeof b; } }), catchOnNonPromise(null));
out.push(catchOnNonPromise({ then() { return 42; } }), thenCall({ then(f) { return "thenable-then"; } }, identity));

// A subclass, its species is what the derived promise is made by, in order, with its own `then`.
class Sub extends Promise {
  static get [Symbol.species]() { note("species"); return Promise; }
}
class Own extends Promise {
  constructor(executor) { note("Own"); super(executor); }
  then(f, g) { note("Own.then"); return super.then(f, g); }
}
const sub = Sub.resolve(10);
out.push(sub instanceof Sub, warm(thenCall, sub, identity) instanceof Promise, thenCall(sub, identity) instanceof Sub);
const own = Own.resolve(11);
out.push(own instanceof Own, thenCall(own, identity) instanceof Own, catchCall(own, identity) instanceof Own);
out.push(Promise.resolve.call(Own, 12) instanceof Own, Promise.resolve.call(Sub, 13) instanceof Sub);
function resolveWith(C, v) { try { return C.resolve(v); } catch (e) { return e.constructor.name + ": " + e.message; } }
repeat((i) => resolveWith(Promise, i));
out.push(resolveWith(Promise, 1) instanceof Promise, resolveWith(Own, 2) instanceof Own, resolveWith({}, 3), resolveWith(function F() {}, 4));
const resolveOf = Promise.resolve;
function fromAnother(v) { try { return resolveOf.call({ constructor: Promise }, v); } catch (e) { return e.message; } }
out.push(warm(fromAnother, 1), fromAnother(2));

// A `then` of a program's own, on one promise and on the prototype, `catch` calls it, `then` of the
// site is the replaced one.
function chained(p) { try { return p.then(identity).catch(identity) instanceof Promise; } catch (e) { return e.constructor.name; } }
out.push(warm(chained, Promise.resolve(20)));
const patched = Promise.resolve(21);
patched.then = function (f, g) { note("patched.then " + typeof f + typeof g); return "patched"; };
out.push(chained(patched), catchCall(patched, identity), thenCall(patched, identity));
const originalThen = Promise.prototype.then;
Promise.prototype.then = function (f, g) { note("proto.then"); return originalThen.call(this, f, g); };
out.push(chained(Promise.resolve(22)) , catchCall(Promise.resolve(23), identity) instanceof Promise);
Promise.prototype.then = originalThen;
out.push(chained(Promise.resolve(24)), catchCall(Promise.resolve(25), identity) instanceof Promise);

// A species the program changed under compiled code, the next `then` asks it.
function chain(p) { return p.then(identity); }
repeat((i) => chain(Promise.resolve(i)));
const species = Object.getOwnPropertyDescriptor(Promise, Symbol.species);
let asked = 0;
Object.defineProperty(Promise, Symbol.species, { configurable: true, get() { asked++; return Promise; } });
chain(Promise.resolve(30)); catchCall(Promise.resolve(31), identity);
Object.defineProperty(Promise, Symbol.species, species);
chain(Promise.resolve(32));
out.push("species asked " + asked);

// A promise whose constructor property was changed, its species is read through it.
const shadowed = Promise.resolve(40);
Object.defineProperty(shadowed, "constructor", { value: { [Symbol.species]: Sub } });
out.push(thenCall(shadowed, identity) instanceof Sub, catchCall(shadowed, identity) instanceof Sub);

// The thunk of the whole thing, a long chain across microtasks, every link through the stubs.
let total = 0;
function chainOf(n) { let p = Promise.resolve(0); for (let i = 0; i < n; i++) p = p.then((v) => v + 1); return p.then((v) => { total += v; }); }
for (let i = 0; i < 200; i++) chainOf(20);
// A rejection with a handler added after the turn that made it is reported, one with a handler at
// once is not.
const late = Promise.reject(new Error("late"));
Promise.resolve().then(() => late.catch((e) => note("late " + e.message)));
(async () => {
  await null; await null; await null; await null; await null; await null;
  out.push("total " + total);
  print(out.join(" | "));
  print(log.join(" ; "));
})();
