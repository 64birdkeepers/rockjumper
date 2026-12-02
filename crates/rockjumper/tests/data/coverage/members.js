const key = "dyn";
const obj = {
  [key]() {
    return 1;
  },
  get a() {
    return 1;
  },
  set a(v) {
    this._a = v;
  },
  plain: function () {
    return 2;
  },
  arrow: () => 3,
};
obj.dyn();
obj.a = obj.a;
class Priv {
  #x = 1;
  #m() {
    return this.#x;
  }
  get #g() {
    return 2;
  }
  static s() {
    return new Priv().#m();
  }
  static #sp() {
    return 0;
  }
}
Priv.s();
const Expr = class Named {
  constructor(v) {
    this.v = v;
  }
};
new Expr(1);
class Base {
  constructor() {
    this.b = 1;
  }
  hello() {
    return "base";
  }
}
class Derived extends Base {
  constructor() {
    super();
    this.d = 2;
  }
  hello() {
    return super.hello() + "!";
  }
}
new Derived().hello();
function defaults(a = 1, { b = 2, c } = {}, [d = 3] = []) {
  return a + b + d;
}
defaults();
defaults(5, { b: 1 }, [0]);
const tpl = `x ${obj.a ? "a" : "b"} y ${defaults()}`;
function tag(strings, ...values) {
  return strings.raw.join("|");
}
tag`a${1}b`;
var w = { q: 1 };
with (w) {
  q = 2;
}
eval("var fromEval = 1;");
const long = [1, 2, 3].map((x) => x * 2).filter((x) => x > 2).reduce((a, b) => a + b, 0) || never();
function never() { return 0; }
