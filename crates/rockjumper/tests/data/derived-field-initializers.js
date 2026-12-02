// A derived class's field initializer runs on the instance its super() answers, in place in a
// compiled constructor. Its answer is dropped and the instance stays, also where the initializer
// hands back to the interpreter midway or throws.
var derivedFieldInitializersResult = (function () {
  var out = [];
  class Base {
    constructor(seed) { this.seed = seed; }
  }
  var kinds = 0;
  function kindOf(i) { kinds++; return i < 1500 ? i : 'text' + i; }
  class Child extends Base {
    #secret = this.seed * 2;
    open = this.seed + 1;
    varying = kindOf(this.seed);
    arrow = () => this.open;
    target = new.target;
    constructor(seed) {
      super(seed);
      this.after = this.open + this.#secret;
    }
    secret() { return this.#secret; }
  }
  class Grandchild extends Child {
    #mine = this.after * 10;
    last = this.#mine + 1;
    constructor(seed) { super(seed); }
    mine() { return this.#mine; }
  }
  var sum = 0, texts = 0, targets = 0;
  for (var i = 0; i < 3000; i++) {
    var c = new Child(i);
    sum += c.open + c.secret() + c.after + c.arrow();
    if (typeof c.varying === 'string') texts++;
    if (c.target === undefined) targets++;
  }
  out.push(sum, texts, targets, kinds);
  var grand = 0;
  for (var j = 0; j < 3000; j++) {
    var g = new Grandchild(j);
    grand += g.mine() + g.last + g.secret();
  }
  out.push(grand, Object.keys(new Grandchild(1)).join(','));
  // An initializer that throws on some instances, the construction failing there.
  var failures = 0, made = 0;
  function check(n) { if (n % 500 === 7) throw new RangeError('bad ' + n); return n; }
  class Checked extends Base {
    value = check(this.seed);
  }
  for (var k = 0; k < 3000; k++) {
    try { made += new Checked(k).value > -1 ? 1 : 0; } catch (error) { if (error instanceof RangeError) failures++; }
  }
  out.push(made, failures);
  // An initializer whose arithmetic gives way once what it reads turns from numbers to text, which
  // hands back from inside it, the instance kept and the rest of it run by the interpreter.
  class Shaped extends Base {
    k = this.seed.k + 1;
    twice = typeof this.k === 'number' ? this.k * 2 : this.k.length;
  }
  var shaped = 0;
  for (var s = 0; s < 40000; s++) {
    var seed = { k: s < 30000 ? s : 'n' + s };
    var made2 = new Shaped(seed);
    shaped += (typeof made2.k === 'number' ? made2.k : 1) + made2.twice +
      (made2.seed === seed ? 1 : 0);
  }
  out.push(shaped);
  // A call's answer that turns from integers to doubles hands back from inside the initializer
  // written out in a compiled constructor. The callee stays a call, its arguments object mapping
  // its parameter, so the initializer's own check is the one that gives way.
  var turn = 0;
  function next(a) { arguments.length; return turn < 80000 ? a : a + 0.5; }
  class Counted extends Base {
    k = next(this.seed) + 1;
    doubled = this.k * 2;
    constructor(seed) { super(seed); this.last = this.doubled + 1; }
  }
  function makeCounted(seed) { return new Counted(seed); }
  var counted = 0;
  for (var c2 = 0; c2 < 100000; c2++) {
    turn = c2;
    var one = makeCounted(c2);
    counted += one.k + one.doubled + one.last + (one instanceof Counted ? 1 : 0);
  }
  out.push(counted);
  // A class with private methods takes the other way, and still has its fields.
  class Methods extends Base {
    #twice() { return this.seed * 2; }
    field = this.#twice();
  }
  var methods = 0;
  for (var m = 0; m < 3000; m++) methods += new Methods(m).field;
  out.push(methods);
  return out.join(' ');
})();
