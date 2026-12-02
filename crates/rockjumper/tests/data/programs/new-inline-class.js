// A class made in the `new` expression itself, held only by the engine's locals while its
// constructor runs.
let t = 0;
const mix = (v) => { t = (t * 31 + (v | 0)) | 0; };

// A class written in the expression, over each kind of parent.
function overArray(n) { return new (class Rows extends Array {})(n); }
function overMap(k) { return new (class Table extends Map {})([[k, k + 1]]); }
function overSet(k) { return new (class Bag extends Set {})([k, k, k + 1]); }
function overError(k) { return new (class Failure extends Error {})("e" + k); }
function overPromise(k) { return new (class Later extends Promise {})((resolve) => resolve(k)); }
function overObject(k) { return new (class Plain extends Object {})(k); }
function overFunction(k) { return new (class Fn extends Function {})("return " + k); }
function overBase(k) { class Base { constructor(v) { this.v = v; } } return new (class Leaf extends Base {})(k); }
function overChain(k) {
  class Root { constructor(v) { this.v = v; } }
  return new (class Top extends (class Mid extends Root {}) {})(k);
}
function overArrayChain(n) { return new (class Top extends (class Mid extends Array {}) {})(n); }
function withFields(n) { return new (class Wide extends Array { a = 1; b = [n]; #c = n; get c() { return this.#c; } })(n); }
function withStatic(n) { return new (class Cnt extends Array { static made = 0; x = ++Cnt.made; })(n); }

for (let i = 0; i < 300; i++) {
  mix(overArray(i % 5).length);
  mix(overMap(i).get(i));
  mix(overSet(i).size);
  mix(overError(i).message.length);
  mix(overObject(i) instanceof Object ? 1 : 0);
  mix(overFunction(i)());
  mix(overBase(i).v);
  mix(overChain(i).v);
  mix(overArrayChain(i % 4).length);
  const w = withFields(i % 7);
  mix(w.length + w.a + w.b[0] + w.c);
  mix(withStatic(2).x);
}
let later = 0;
for (let i = 0; i < 40; i++) overPromise(i).then((v) => { later += v; });

// The same through a spread, a bound function and Reflect.construct.
function spreadNew(args) { return new (class Rows extends Array {})(...args); }
function boundNew(n) { return new ((class Rows extends Array {}).bind(null, n))(); }
function reflected(n) { return Reflect.construct(class A extends Array {}, [n], class B extends Array {}); }
function reflectedBack(n) { const B = class B extends Array {}; return Reflect.construct(class A extends Array {}, [n], B) instanceof B; }
for (let i = 0; i < 300; i++) {
  mix(spreadNew([i % 3 + 1]).length);
  mix(spreadNew([1, 2, 3]).length);
  mix(boundNew(i % 4).length);
  mix(reflected(i % 3).length);
  mix(reflectedBack(2) ? 1 : 0);
}

// A proxy made in the expression, with a trap that constructs.
function viaProxy(k) {
  return new (new Proxy(class Q extends Array {}, { construct(target, args, newTarget) { return Reflect.construct(target, args, newTarget); } }))(k);
}
function viaProxyOfPlain(k) {
  return new (new Proxy(class { constructor(v) { this.v = v; } }, {}))(k);
}
for (let i = 0; i < 200; i++) { mix(viaProxy(i % 3).length); mix(viaProxyOfPlain(i).v); }

// A species getter that answers a new class each time, the class is in a Rust local only.
function speciesNew(source) {
  source.constructor = { get [Symbol.species]() { return class Mine extends Array {}; } };
  return source.map((x) => x + 1);
}
for (let i = 0; i < 100; i++) {
  const r = speciesNew([i, i + 1, i + 2]);
  mix(r.length + r[0] + (r instanceof Array ? 1 : 0));
}

// And hot enough to be compiled, the construct in a loop with garbage between.
function hot(n) {
  let s = 0;
  for (let i = 0; i < n; i++) {
    const junk = { i, j: [i, i] };
    const a = new (class Hot extends Array { k = junk.i; })(2);
    s += a.length + a.k + junk.j.length;
  }
  return s;
}
for (let r = 0; r < 30; r++) mix(hot(400));

Promise.resolve().then(() => { mix(later); print(t); });
