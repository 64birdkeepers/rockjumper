// Constructing in the chain, derived classes and `super()` to JavaScript parents at three levels,
// fields, private methods and returned objects.
var out = [];
class A {
  a = 1;
  #secret = 7;
  constructor(x) { this.x = x; this.seenA = new.target.name; }
  peek() { return this.#secret; }
}
class B extends A {
  b = 2;
  constructor(x, y) { super(x); this.y = y; this.seenB = new.target.name; }
}
class C extends B {
  c = 3;
  #own() { return 'own'; }
  constructor(x, y, z) { super(x, y); this.z = z; }
  call() { return this.#own(); }
}
class D extends C {}
var sum = 0;
for (var r = 0; r < 3000; r++) {
  var made = r % 2 ? new C(r, 1, 2) : new D(r, 1, 2);
  sum += made.x + made.y + made.z + made.a + made.b + made.c + made.peek();
}
out.push(sum);
var d = new D(1, 2, 3);
out.push([d.seenA, d.seenB, d instanceof D, d instanceof A, d.call(), Object.keys(d).join('')].join(','));

class Returns { constructor() { return { kind: 'own object' }; } }
class Heir extends Returns { constructor() { super(); this.added = true; } }
var heir = new Heir();
out.push(heir.kind + ':' + heir.added + ':' + (heir instanceof Heir));
class GivesBack extends A { constructor() { super(5); return { given: 'back' }; } }
out.push(new GivesBack().given);

class Forgets extends A { constructor() { } }
try { new Forgets(); out.push('no error'); } catch (e) { out.push(e instanceof ReferenceError ? 'forgot super' : String(e)); }
class Twice extends A { constructor() { super(1); super(2); } }
try { new Twice(); out.push('no error'); } catch (e) { out.push(e instanceof ReferenceError ? 'super twice' : String(e)); }
class Early extends A { constructor() { return; } }
try { new Early(); out.push('no error'); } catch (e) { out.push(e instanceof ReferenceError ? 'returned early' : String(e)); }
class Primitive extends A { constructor() { super(1); return 5; } }
try { new Primitive(); out.push('no error'); } catch (e) { out.push(e instanceof TypeError ? 'returned a number' : String(e)); }

function Other() {}
Other.prototype.other = true;
var built = Reflect.construct(C, [1, 2, 3], Other);
out.push([built.other, built.seenA, built.seenB, built instanceof C].join(','));

class List extends Array { constructor(...items) { super(...items); this.tag = 'list'; } }
var list = new List(1, 2, 3);
out.push(list.length + ':' + list.tag + ':' + Array.isArray(list));
class Oops extends Error { constructor(m) { super(m); this.extra = 1; } }
var oops = new Oops('m');
out.push(oops.message + ':' + oops.extra + ':' + (oops instanceof Error));
class Table extends Map { constructor() { super([[1, 2]]); } }
out.push(new Table().get(1));
function Plain(v) { this.v = v; }
var Bound = Plain.bind(null, 9);
Bound.prototype = Plain.prototype;
class FromBound extends Bound { constructor() { super(); } }
out.push(new FromBound().v);
var Proxied = new Proxy(A, {});
class FromProxy extends Proxied { constructor() { super(4); } }
out.push(new FromProxy().x);

function Legacy(v) { this.v = v; this.target = new.target === LegacyHeir; }
class LegacyHeir extends Legacy { constructor(...rest) { super(...rest); this.n = rest.length; } }
var heirs = 0;
for (var r = 0; r < 500; r++) heirs += new LegacyHeir(r, 7).v;
var lh = new LegacyHeir(6, 7);
out.push(heirs + ':' + lh.v + ':' + lh.target + ':' + lh.n);
class ByArrow extends A { constructor() { var go = () => super(8); go(); this.after = this.x; } }
out.push(new ByArrow().after);
class ByEval extends A { constructor() { eval('super(9)'); } }
out.push(new ByEval().x);
class Throws { constructor() { throw new RangeError('no'); } }
class Catches extends Throws { constructor() { try { super(); } catch (e) { out.push('caught ' + e.name); } return {}; } }
new Catches();
class NotCtor extends A { constructor() { super(); } }
Object.setPrototypeOf(NotCtor, Math.max);
try { new NotCtor(); out.push('no error'); } catch (e) { out.push(e instanceof TypeError ? 'not a constructor' : String(e)); }
function deep(n) { class L extends A { constructor() { super(n); } } return n ? deep(n - 1) + new L().x : 0; }
out.push(deep(200));

var constructInChainResult = out.join(' ');
