// Private methods and accessors installed on many instances, which the engine installs as it did
// on the last instance of the same layout: instances of two layouts in turn, an object handed
// back by a base constructor once and twice, one made non-extensible, which refuses them as the
// proposal that non-extensible applies to private has it, a proxy, a prototype, and classes made
// again after collections, each answering its own methods.
var privateMethodsRememberedResult = (function () {
  const out = [];
  class Base {
    constructor(i) {
      if (i % 3 === 0) this.extra = i;
      this.i = i;
    }
  }
  class C extends Base {
    #count = 0;
    #twice() { return this.i * 2; }
    #plus(n) { return this.i + n; }
    get #half() { return this.i / 2; }
    set #only(v) { this.#count += v; }
    get #both() { return this.#count; }
    set #both(v) { this.#count = v; }
    constructor(i) { super(i); }
    sum() {
      this.#only = 1;
      this.#both = this.#both + 1;
      return this.#twice() + this.#plus(1) + this.#half + this.#both;
    }
    static has(o) { return #twice in o && #half in o && #only in o; }
  }
  let total = 0;
  let branded = 0;
  for (let i = 0; i < 6000; i++) {
    const c = new C(i);
    total += c.sum();
    if (C.has(c)) branded++;
  }
  out.push(total, branded);

  class Hand {
    constructor(o) { return o; }
  }
  class Takes extends Hand {
    #m() { return 'm'; }
    get #g() { return 'g'; }
    constructor(o) { super(o); }
    static read(o) { return o.#m() + o.#g; }
    static has(o) { return #m in o; }
  }
  let taken = '';
  for (let i = 0; i < 3000; i++) {
    const o = { n: i };
    new Takes(o);
    if (i % 1000 === 0) taken += Takes.read(o);
  }
  out.push(taken);
  const twice = { n: 1 };
  new Takes(twice);
  try {
    new Takes(twice);
    out.push('no error');
  } catch (error) {
    out.push(error.constructor.name + ': ' + error.message);
  }
  const closed = { n: 2 };
  Object.preventExtensions(closed);
  try {
    new Takes(closed);
    out.push('no error');
  } catch (error) {
    out.push(error.constructor.name + ' ' + (Takes.has(closed) ? 'branded' : 'unbranded'));
  }
  const proxy = new Proxy({ n: 3 }, {});
  new Takes(proxy);
  out.push(Takes.read(proxy));
  class Other { constructor() { this.n = 4; } }
  new Takes(Other.prototype);
  out.push(Takes.read(Other.prototype), Takes.has(new Other()));

  let made = 0;
  for (let round = 0; round < 6; round++) {
    const Made = class extends Base {
      #own() { return round; }
      get #shown() { return round * 10; }
      constructor(i) { super(i); }
      read() { return this.#own() + this.#shown; }
    };
    for (let i = 0; i < 500; i++) made += new Made(i).read();
    if (typeof gc === 'function') gc();
  }
  out.push(made);
  return out.join(' ');
})();
