var log = [];
class Node { constructor(origin) { this.origin = origin; this.kind = new.target.name; } get tag() { return "N" + this.origin; } }
class Expr extends Node { f = 7; constructor(origin, a) { super(origin * 2); this.a = a; } }
class Dot extends Expr { g = this.a + 1; constructor(origin, a, name) { super(origin, a); this.name = name; } }
class Leaf extends Node {}
class Leaf2 extends Leaf {}
class WithField extends Node { z = 5; }
function F(x) { this.fx = x; }
class FromFn extends F { constructor(x) { super(x + 1); this.own = x; } }
class Early extends Node { constructor(o) { if (o === -1) { this.x = 1; } super(o); } }
class Returns extends Node { constructor(o) { super(o); if (o === -2) return { replaced: true }; if (o === -3) return 5; } }
class Twice extends Node { constructor(o) { super(o); if (o === -4) super(o); } }
class Maybe extends Node { constructor(o) { if (o !== -5) super(o); } }
class Arrow extends Node { constructor(o) { super(o); this.get = () => this.origin; } }
class Priv extends Node { #p = 3; #m() { return this.#p; } constructor(o) { super(o); this.q = this.#m(); } }
class Tried extends Node { constructor(o) { try { super(o === -6 ? null.x : o); } catch (e) { super(99); this.caught = true; } } }
class Sup extends Node { constructor(o) { super(o); this.t = super.tag; } }
class Thrower extends Node { constructor(o) { super(o); if (o === -7) throw new Error("boom"); } }
function describe(o) { return Object.keys(o).sort().map(k => k + "=" + (typeof o[k] === "function" ? "fn" : o[k])).join(",") + "|" + Object.getPrototypeOf(o).constructor.name; }
function make(i) {
  var d = new Dot(i, i + 1, "x"), l = new Leaf(i), l2 = new Leaf2(i), w = new WithField(i), f = new FromFn(i), s = new Sup(i);
  return d.a + d.origin + l.origin + l2.origin + w.z + f.fx + d.g + d.f + s.t.length;
}
var sum = 0;
for (var i = 0; i < 3000; i++) sum += make(i);
log.push(sum);
log.push(describe(new Dot(2, 3, "n")), describe(new Leaf2(4)), describe(new WithField(1)), describe(new FromFn(3)));
log.push(describe(new Dot("s", 3, "n")));  // a string origin, deopting in Expr before super
log.push(describe(new Dot(2, "a", "n")));  // a string a, the initialiser's + deopting after super
function tryNew(f) { try { return describe(f()); } catch (e) { return e.constructor.name; } }
for (var j = 0; j < 500; j++) { new Early(j); new Returns(j); new Twice(j); new Maybe(j); new Arrow(j); new Priv(j); new Tried(j); new Thrower(j); }
log.push(tryNew(() => new Early(-1)), tryNew(() => new Returns(-2)), tryNew(() => new Returns(-3)), tryNew(() => new Twice(-4)), tryNew(() => new Maybe(-5)));
log.push(tryNew(() => new Arrow(8)), new Arrow(8).get(), tryNew(() => new Priv(1)), tryNew(() => new Tried(-6)), tryNew(() => new Thrower(-7)), tryNew(() => new Sup(3)));
Object.setPrototypeOf(Leaf, FromFn);  // a chain changing under compiled code
log.push(describe(new Leaf(10)));
var derivedResult = log.join(" / ");
