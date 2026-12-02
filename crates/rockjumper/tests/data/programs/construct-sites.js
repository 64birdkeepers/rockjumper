// One `new` site with every kind of constructor behind it, counting what each construct evaluated
// to.
function Plain(a, b) { this.a = a; this.b = b; }
Plain.prototype.sum = function() { return this.a + this.b; };

// A constructor whose body returns an object, the construct is that object, not the receiver.
function Replacing(a, b) { this.a = a; return { a: a * 2, b: b, sum: function() { return this.a + this.b; } }; }

// One whose body returns a primitive, the receiver stands, and the primitive is dropped.
function Ignoring(a, b) { this.a = a; this.b = b; return a + b; }

class Base {
    constructor(a, b) { this.a = a; this.b = b; }
    sum() { return this.a + this.b; }
}
// A derived class, its receiver is the base's to make, which a fast path must refuse.
class Derived extends Base {
    constructor(a, b) { super(a + 1, b); this.c = a - b; }
    sum() { return super.sum() + this.c; }
}
// One with no constructor of its own, which is the whole construct.
class DefaultDerived extends Base {}
// Fields, which run before the body, and a private method, which is on the instance.
class Fielded extends Base {
    #scale = 3;
    extra = 7;
    constructor(a, b) { super(a, b); this.d = this.#times(a); }
    #times(x) { return x * this.#scale; }
    sum() { return this.a + this.b + this.extra + this.d; }
}
// A native at the same site, and a subclass of one.
class Counted extends Array {
    constructor(a, b) { super(a & 7); this.b = b; }
    sum() { return this.length + this.b; }
}
// A bound constructor, and a proxy with a trap, both are built by something other than the
// ordinary path.
var Bound = Plain.bind(null, 5);
var Trapped = new Proxy(Plain, {
    construct: function(target, args, newTarget) { return Reflect.construct(target, [args[0] + 100, args[1]], newTarget); }
});

var kinds = [Plain, Replacing, Ignoring, Base, Derived, DefaultDerived, Fielded, Counted, Bound, Trapped];

function build(kind, a, b) { return new kind(a, b); }

function scoreOf(made) {
    if (typeof made !== 'object' || made === null) return -1;
    var score = typeof made.sum === 'function' ? made.sum() | 0 : 0;
    if ('a' in made) score += made.a | 0;
    if ('b' in made) score += (made.b | 0) * 2;
    return score | 0;
}

var total = 0;
// The site inside `build` sees ten constructors in turn, past four it remembers none of them,
// which is the megamorphic construct, and the first round of each is the one nothing has learned.
for (var round = 0; round < 3000; round++) {
    for (var at = 0; at < kinds.length; at++) {
        total = (total + scoreOf(build(kinds[at], round & 1023, at))) & 0x3FFFFFFF;
    }
}
// A monomorphic site beside it, which is what the fast path is for, the record holds, and every
// construct after the first is the caller's own to make.
function one(a) { return new Plain(a, a + 1); }
for (var i = 0; i < 40000; i++) total = (total + one(i & 255).sum()) & 0x3FFFFFFF;

// A constructor that throws, caught, the half-made instance is dropped and nothing is counted.
function Throwing(a) { if (a & 1) throw new Error('odd'); this.a = a; }
var caught = 0;
for (var j = 0; j < 4000; j++) {
    try { total = (total + new Throwing(j).a) & 0x3FFFFFFF; } catch (error) { caught++; }
}

// `new.target` reaches the body, and a construct made by `Reflect.construct` names another.
function Targeted() { this.name = new.target === Targeted ? 1 : 2; }
var targets = 0;
for (var k = 0; k < 4000; k++) {
    targets += new Targeted().name + Reflect.construct(Targeted, [], Plain).name;
}
print('construct-sites ' + total + ' ' + caught + ' ' + targets);
