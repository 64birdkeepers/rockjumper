// An arrow's `this`, `new.target`, home object and `arguments` read as captured bindings, in
// methods, derived constructors, fields and generators.
var arrowBindingsResult = (function () {
    var out = [];
    var log = function () { out.push(Array.prototype.join.call(arguments, ' ')); };
    class A { constructor() { this.v = 1; } m() { return (() => () => this.v)()(); } }
    class B { constructor(x) { this.x = x; } hi() { return 'B' + this.x; } }
    class C extends B {
        constructor(n) {
            var early = () => this, threw = false;
            try { early(); } catch (e) { threw = e instanceof ReferenceError; }
            var call = (k) => super(k);
            call(n);
            var again = false;
            try { call(n); } catch (e) { again = e instanceof ReferenceError; }
            this.s = (() => super.hi())() + threw + again + (early() === this);
        }
        hi() { return 'C'; }
    }
    function NT() { return (() => new.target)(); }
    function F(a, b) { return (() => arguments.length + ':' + arguments[0])(); }
    function G() { var arguments; return (() => typeof arguments)(); }
    function H(arguments) { return (() => arguments)(); }
    function M(a) { var f = () => arguments[0]; a = 9; return f(); }
    class E { constructor() { this.k = 3; } m() { return eval('this.k') + eval('(() => this.k)()'); } }
    class D extends B { constructor() { eval('super(11)'); this.t = eval('this === (() => this)()'); } }
    class S extends B { m() { return eval('super.hi()'); } }
    class K { x = () => this; static s = () => this; static { K.b = (() => this)(); } }
    class Gn { constructor() { this.q = 5; } *g() { yield (() => this.q)(); } }
    function W() { with ({ this: 99 }) { return (() => this)(); } }
    function P(f = () => this) { return f(); }
    var base = { g() { return 'base'; } };
    var derived = { __proto__: base, g() { return (() => super.g())() + '!'; } };
    class L extends B { constructor() { super(1); this.f = () => this.x; } }
    var sum = 0;
    for (var round = 0; round < 2000; round++) {
        sum += new A().m() + new C(round).x + new L().f();
        if (new NT() !== NT || NT() !== undefined) sum -= 1e9;
        sum += F(round, 2).length + M(round) + H(round);
        sum += new E().m() + new D().x + new K().x().constructor.name.length;
        sum += new Gn().g().next().value;
    }
    log(sum, new C(4).s, G(1), new S(4).m(), K.s() === K, K.b === K, W.call('x') == 'x', P.call(base) === base, derived.g(), new D().t);
    log((() => this)() === globalThis);
    var got = out.join(' ');
    var want = '4076890 B4truetruetrue object B4 true true true true base! true true';
    return got === want ? 'arrows ok' : 'arrows wrong: ' + got;
})();
