// `Error.prototype.stack` is an accessor, whose setter writes the receiver's own `stack` and
// never the inherited accessor.
const set = Object.getOwnPropertyDescriptor(Error.prototype, "stack").set;
const get = Object.getOwnPropertyDescriptor(Error.prototype, "stack").get;
const log = [];
function note(what, run) { try { run(); log.push(what + ":ok"); } catch (e) { log.push(what + ":" + e.constructor.name); } }
// An error, before and after an assignment.
const err = new Error("boom");
log.push("captured:" + (typeof get.call(err) === "string"));
note("nonstring", () => { err.stack = 5; });
log.push("kept:" + (typeof get.call(err) === "string"));
err.stack = "mine";
const own = Object.getOwnPropertyDescriptor(err, "stack");
log.push("own:" + own.value + "," + own.writable + "," + own.enumerable + "," + own.configurable);
// A plain object inheriting the accessor, and one with no prototype at all.
const plain = Object.create(Error.prototype);
plain.stack = "sentinel";
log.push("plain:" + JSON.stringify(Object.getOwnPropertyDescriptor(plain, "stack")));
const bare = { __proto__: null };
set.call(bare, "bare");
log.push("bare:" + bare.stack);
// The home object refuses, whatever it is asked with.
note("home-set", () => set.call(Error.prototype, ""));
note("home-assign", () => { Error.prototype.stack = ""; });
// An own accessor, its setter receives the value, without one, the write is refused.
const withSetter = new Error("m");
let seen;
Object.defineProperty(withSetter, "stack", { get: () => seen, set: (v) => { seen = v; }, configurable: true });
set.call(withSetter, "through");
log.push("through:" + seen);
const readOnly = new Error("m");
Object.defineProperty(readOnly, "stack", { get: () => "only", configurable: true });
note("no-setter", () => set.call(readOnly, "x"));
// `Error.captureStackTrace`'s accessor answers an assignment by replacing itself.
const target = {};
Error.captureStackTrace(target);
log.push("capture:" + (typeof target.stack === "string"));
target.stack = "replaced";
log.push("replaced:" + target.stack + "," + Object.getOwnPropertyDescriptor(target, "stack").writable);
// Under load, so the sites and any compiled form see it thousands of times.
let total = 0;
for (let r = 0; r < 4000; r++) {
  const e = new Error("r" + r);
  e.stack = "s" + r;
  total += e.stack.length;
  const o = Object.create(Error.prototype);
  o.stack = "o";
  total += o.stack.length;
}
print("error-stack " + total + " " + log.join(" "));
