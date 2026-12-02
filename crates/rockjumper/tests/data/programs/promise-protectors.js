// What promises, arrays and regexps ask before building answers, skipped while unchanged and asked
// again once changed.
const log = [];
let t = 0;
const mix = (v) => { t = (t * 31 + (typeof v === "number" ? v | 0 : String(v).length * 7 + 3)) | 0; };

const warmPromises = () => {
  for (let i = 0; i < 1500; i++) Promise.resolve(i).then((x) => x + 1).catch(() => 0);
};
const warmArrays = () => {
  for (let i = 0; i < 1500; i++) mix([i, 2, 3].map((x) => x * 2).filter((x) => x > 2).slice(1).length);
};
const warmSplit = () => {
  for (let i = 0; i < 1500; i++) mix("a,b,c".split(/,/).length + "x1y22z".replace(/\d+/g, "#").length);
};

class Derived extends Promise {
  constructor(executor) { log.push("Derived"); super(executor); }
}
class Mine extends Array {}
class Splitter extends RegExp { constructor(source, flags) { log.push("Splitter"); super(source, flags); } }

const descriptorOf = (object, key) => Object.getOwnPropertyDescriptor(object, key);
const speciesOfPromise = descriptorOf(Promise, Symbol.species);
const speciesOfArray = descriptorOf(Array, Symbol.species);
const speciesOfRegExp = descriptorOf(RegExp, Symbol.species);
const originalThen = Promise.prototype.then;
const originalPromiseConstructor = Promise.prototype.constructor;

warmPromises();
warmArrays();
warmSplit();

// A promise's `constructor` replaced, `then` builds what the new one says.
const steps = [];
steps.push(() => {
  Promise.prototype.constructor = Derived;
  const p = Promise.resolve(1).then((x) => x);
  log.push("derived:" + (p instanceof Derived));
  Promise.prototype.constructor = originalPromiseConstructor;
  const q = Promise.resolve(1).then((x) => x);
  log.push("plain again:" + (q instanceof Derived));
});

// `Promise[Symbol.species]` redefined, then put back.
steps.push(() => {
  Object.defineProperty(Promise, Symbol.species, { get() { log.push("species"); return Derived; }, configurable: true });
  const p = Promise.resolve(2).then((x) => x);
  log.push("species derived:" + (p instanceof Derived));
  Object.defineProperty(Promise, Symbol.species, speciesOfPromise);
  const q = Promise.resolve(2).then((x) => x);
  log.push("species restored:" + (q instanceof Derived));
});

// `then` replaced, a thenable that is a native promise is adopted through it, and `Promise.all`
// calls it on every element, an `await` of a native promise does not.
steps.push(() => {
  Promise.prototype.then = function (onFulfilled, onRejected) { log.push("then"); return originalThen.call(this, onFulfilled, onRejected); };
  Promise.resolve(Promise.resolve(3));
  Promise.all([Promise.resolve(4), 5]);
  (async () => { await Promise.resolve(6); })();
  Promise.prototype.then = originalThen;
  Promise.resolve(Promise.resolve(7));
  log.push("then restored");
});

// `then` deleted, then restored.
steps.push(() => {
  delete Promise.prototype.then;
  let threw = false;
  try { Promise.resolve(8).then((x) => x); } catch (e) { threw = e instanceof TypeError; }
  log.push("deleted then threw:" + threw);
  Promise.prototype.then = originalThen;
  Promise.resolve(8).then((x) => x);
});

// A promise of its own, an own `constructor`, which no layout check may skip.
steps.push(() => {
  const p = Promise.resolve(9);
  p.constructor = Derived;
  const q = p.then((x) => x);
  log.push("own constructor:" + (q instanceof Derived));
});

// `Array[Symbol.species]` redefined, then put back.
steps.push(() => {
  Object.defineProperty(Array, Symbol.species, { get() { log.push("array species"); return Mine; }, configurable: true });
  const mapped = [1, 2, 3].map((x) => x);
  log.push("mapped:" + (mapped instanceof Mine) + (mapped.length));
  log.push("filtered:" + ([1, 2, 3].filter((x) => x > 1) instanceof Mine));
  log.push("sliced:" + ([1, 2, 3].slice(1) instanceof Mine));
  log.push("concat:" + ([1].concat([2]) instanceof Mine));
  log.push("spliced:" + ([1, 2, 3].splice(0, 1) instanceof Mine));
  Object.defineProperty(Array, Symbol.species, speciesOfArray);
  log.push("restored:" + ([1, 2, 3].map((x) => x) instanceof Mine));
});

// An array's `constructor` replaced on the prototype, and an own one on an instance.
steps.push(() => {
  const original = Array.prototype.constructor;
  Array.prototype.constructor = Mine;
  log.push("proto constructor:" + ([1, 2].map((x) => x) instanceof Mine));
  Array.prototype.constructor = original;
  const a = [1, 2, 3];
  a.constructor = Mine;
  log.push("own constructor:" + (a.map((x) => x) instanceof Mine));
  log.push("others stay plain:" + ([1, 2, 3].map((x) => x) instanceof Mine));
});

// `RegExp[Symbol.species]` redefined, `split` builds the splitter it names.
steps.push(() => {
  Object.defineProperty(RegExp, Symbol.species, { get() { log.push("regexp species"); return Splitter; }, configurable: true });
  log.push("split:" + "a,b,c".split(/,/).length);
  Object.defineProperty(RegExp, Symbol.species, speciesOfRegExp);
  log.push("split restored:" + "a,b,c".split(/,/).length);
});

// Each step runs in its own turn, settling what one queued before the next replaces anything,
// warmed again between them so the plain paths are hot.
let at = 0;
const next = () => {
  if (at === steps.length) {
    Promise.resolve().then(() => { mix(log.join(",")); print(log.join("|")); print(t); });
    return;
  }
  warmPromises();
  warmArrays();
  warmSplit();
  steps[at++]();
  Promise.resolve().then(() => Promise.resolve()).then(() => Promise.resolve()).then(next);
};
next();
