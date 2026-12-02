// A derived class's private methods put on its super() answer by compiled code: fields that call
// them, an initializer whose field changes kind late so that it hands back, a base that sometimes
// adds a property first, a base that hands back an object of its own, which takes them one by one
// and refuses a second time, and an initializer that throws.
var derivedPrivateInPlaceResult = (function () {
  const out = [];
  class Base {
    constructor(i) {
      this.i = i;
      if (i % 7 === 0) this.seventh = true;
    }
  }
  class C extends Base {
    #twice() { return this.i * 2; }
    #tag() { return this.i > 4000 ? 'late' : 1; }
    #f = this.#twice();
    #g = this.#tag();
    constructor(i) { super(i); }
    read() { return this.#f + (typeof this.#g === 'string' ? 1000 : this.#g) + this.#twice(); }
    static has(o) { return #twice in o && #tag in o; }
  }
  let total = 0;
  let branded = 0;
  for (let i = 0; i < 6000; i++) {
    const c = new C(i);
    total += c.read();
    if (C.has(c)) branded++;
  }
  out.push(total, branded);

  const handed = { i: 3 };
  class Hands { constructor(i) { return i === -1 ? handed : this; } }
  class D extends Hands {
    #m() { return 'm'; }
    #n = this.#m() + 'n';
    constructor(i) { super(i); }
    static read(o) { return o.#m() + o.#n; }
  }
  let read = '';
  for (let i = 0; i < 3000; i++) {
    const d = new D(i);
    if (i % 1000 === 0) read += D.read(d);
  }
  new D(-1);
  read += D.read(handed);
  try {
    new D(-1);
    read += ' no error';
  } catch (error) {
    read += ' ' + error.constructor.name;
  }
  out.push(read);

  let thrown = 0;
  class E extends Base {
    #m() { return this.i; }
    #f = (() => { if (this.#m() % 1000 === 999) throw new RangeError('no'); return 0; })();
    constructor(i) { super(i); }
  }
  for (let i = 0; i < 4000; i++) {
    try {
      new E(i);
    } catch (error) {
      if (error instanceof RangeError) thrown++;
    }
  }
  out.push(thrown);
  return out.join(' ');
})();
