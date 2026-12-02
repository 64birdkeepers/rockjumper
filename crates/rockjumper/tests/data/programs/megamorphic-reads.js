// One read site over more layouts than any cache holds, answered by the engine's shared table.
function shape0(i) { return { x: i, za0: 1, zb0: 2 }; }
function shape1(i) { return { a1: 1, x: i, za1: 1, zb1: 2, zc1: 3 }; }
function shape2(i) { return { a2: 1, b2: 2, x: i }; }
function shape3(i) { return { a3: 1, b3: 2, c3: 3, x: i, za3: 1 }; }
function shape4(i) { return { a4: 1, b4: 2, c4: 3, d4: 4, x: i, za4: 1, zb4: 2 }; }
function shape5(i) { return { x: i, za5: 1, zb5: 2, zc5: 3 }; }
function shape6(i) { return { a6: 1, x: i }; }
function shape7(i) { return { a7: 1, b7: 2, x: i, za7: 1 }; }
function shape8(i) { return { a8: 1, b8: 2, c8: 3, x: i, za8: 1, zb8: 2 }; }
function shape9(i) { return { a9: 1, b9: 2, c9: 3, d9: 4, x: i, za9: 1, zb9: 2, zc9: 3 }; }
function shape10(i) { return { x: i }; }
function shape11(i) { return { a11: 1, x: i, za11: 1 }; }
function shape12(i) { return { a12: 1, b12: 2, x: i, za12: 1, zb12: 2 }; }
function shape13(i) { return { a13: 1, b13: 2, c13: 3, x: i, za13: 1, zb13: 2, zc13: 3 }; }
var makers = [shape0, shape1, shape2, shape3, shape4, shape5, shape6, shape7, shape8, shape9, shape10, shape11, shape12, shape13];

var things = [];
for (var at = 0; at < makers.length; at++) things.push(makers[at](at + 1));

// The name is on the receiver, at a different slot in each layout.
function readX(thing) { return thing.x; }
// And one read of a name that is on a prototype, which the table guards by the generation.
function Base(v) { this.v = v; }
Base.prototype.shared = 41;
function Derived(v) { this.v = v; this.extra = 1; }
Derived.prototype = Object.create(Base.prototype);
function Third(v) { this.v = v; this.a = 1; this.b = 2; }
Third.prototype = Object.create(Base.prototype);
function Fourth(v) { this.v = v; this.c = 3; }
Fourth.prototype = Object.create(Base.prototype);
function Fifth(v) { this.v = v; this.d = 4; this.e = 5; }
Fifth.prototype = Object.create(Base.prototype);
function Sixth(v) { this.v = v; this.f = 6; this.g = 7; this.h = 8; }
Sixth.prototype = Object.create(Base.prototype);
function Seventh(v) { this.v = v; this.i = 9; }
Seventh.prototype = Object.create(Base.prototype);
function Eighth(v) { this.v = v; this.j = 10; this.k = 11; }
Eighth.prototype = Object.create(Base.prototype);
function Ninth(v) { this.v = v; this.l = 12; this.m = 13; this.n = 14; }
Ninth.prototype = Object.create(Base.prototype);
function Tenth(v) { this.v = v; this.o = 15; }
Tenth.prototype = Object.create(Base.prototype);
var inherited = [new Base(1), new Derived(2), new Third(3), new Fourth(4), new Fifth(5),
                 new Sixth(6), new Seventh(7), new Eighth(8), new Ninth(9), new Tenth(10)];
function readShared(thing) { return thing.shared; }

var total = 0;
for (var round = 0; round < 200000; round++) {
    for (var i = 0; i < things.length; i++) total = (total + readX(things[i])) & 0x3FFFFFFF;
    for (var j = 0; j < inherited.length; j++) total = (total + readShared(inherited[j])) & 0x3FFFFFFF;
}
print('megamorphic-reads ' + total);
