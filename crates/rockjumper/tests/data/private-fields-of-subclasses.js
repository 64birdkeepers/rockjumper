// A base class's private fields and methods on its subclasses' instances, whose layouts differ,
// with a third subclass that comes only once the first two are compiled. Its instances keep their
// fields apart from the others', a field defined twice on one object throws, and the brand checks
// answer by the object, not by its layout.
class Base {
    #a = 1;
    #b = 2;
    #scale() { return this.#a * 10; }
    get a() { return this.#a; }
    sum() { return this.#a + this.#b + this.#scale(); }
    bump(by) { this.#a += by; return this.#a; }
    static has(o) { return #a in o; }
}
class One extends Base { one = 1; }
class Two extends Base { two = 2; constructor() { super(); this.extra = 'x'; } }
class Three extends Base { three = 3; }

// Returns any object from its constructor, so a subclass stamps its fields on it.
class Return { constructor(o) { return o; } }
class Stamp extends Return { #mark = 'm'; static mark(o) { return o.#mark; } }

let total = 0;
for (let i = 0; i < 400; i++) {
    const one = new One();
    const two = new Two();
    total += one.sum() + two.sum() + one.bump(i % 3) + two.a;
}
let late = 0;
for (let i = 0; i < 200; i++) {
    const three = new Three();
    late += three.sum() + three.bump(1);
}

const plain = {};
new Stamp(plain);
let twice = 'no error';
try {
    new Stamp(plain);
} catch (error) {
    twice = error instanceof TypeError ? 'TypeError' : String(error);
}
const frozenFree = Object.preventExtensions({});
let stamped = 'no error';
try {
    new Stamp(frozenFree);
    stamped = Stamp.mark(frozenFree);
} catch (error) {
    stamped = error.constructor.name;
}
let foreign = 'no error';
try {
    Base.prototype.sum.call({});
} catch (error) {
    foreign = error instanceof TypeError ? 'TypeError' : String(error);
}

var privateFieldsOfSubclassesResult = [
    total, late, Base.has(new One()), Base.has({}), Base.has(new Three()),
    Stamp.mark(plain), twice, foreign, typeof stamped,
].join(' ');
