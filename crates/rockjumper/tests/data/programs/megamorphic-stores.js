// One store site adding a property to more layouts than any cache holds, the addition from the
// shared table.
function makeA(i) { return { a: i }; }
function makeB(i) { return { b: i, c: i + 1 }; }
function makeC(i) { return { d: i, e: i + 1, f: i + 2 }; }
function makeD(i) { return { g: i }; }
function makeE(i) { return { h: i, j: i + 1 }; }
function makeF(i) { return { k: i, l: i + 1, m: i + 2, n: i + 3 }; }
function makeG(i) { return { o: i, p: i + 1 }; }
function makeH(i) { return { q: i }; }
function makeI(i) { return { r: i, s: i + 1, t: i + 2 }; }
function makeJ(i) { return { u: i }; }
function makeK(i) { return { v: i, w: i + 1 }; }
function makeL(i) {
    // Enough fields that the new slot is past whatever the object holds in itself.
    return { f0: i, f1: 1, f2: 2, f3: 3, f4: 4, f5: 5, f6: 6, f7: 7, f8: 8, f9: 9, f10: 10, f11: 11 };
}
var makers = [makeA, makeB, makeC, makeD, makeE, makeF, makeG, makeH, makeI, makeJ, makeK, makeL];

// The one site every addition goes through.
function tag(thing, value) { thing.tag = value; return thing; }

function sum(thing) {
    var total = 0;
    for (var key in thing) { var got = thing[key]; if (typeof got === 'number') total += got; }
    return total;
}

var total = 0;
for (var round = 0; round < 120000; round++) {
    for (var at = 0; at < makers.length; at++) {
        total = (total + sum(tag(makers[at](at), round & 15))) & 0x3FFFFFFF;
    }
}

// The same site, now asked to add to things it must refuse.
var frozen = Object.freeze({ a: 1 });
var sealed = Object.seal({ b: 2 });
var proto = { c: 3 };
var child = Object.create(proto);           // `proto` is a prototype, adding to it moves the
                                            // generation every guard is written against
var array = [1, 2, 3];
var trapped = new Proxy({ d: 4 }, { set: function(target, key, value) { target[key] = value + 1; return true; } });
var refused = [frozen, sealed, proto, array, trapped, child];
var marks = 0;
for (var again = 0; again < 20000; again++) {
    for (var which = 0; which < refused.length; which++) {
        var thing = refused[which];
        try { tag(thing, again & 7); } catch (error) { marks++; }
        if (thing.tag !== undefined) marks += thing.tag | 0;
        // The prototype's new property has to be visible through the child.
        if (child.tag !== undefined) marks += 1;
    }
    // And once the prototype has gained it, a fresh child inherits it.
    if (Object.create(proto).tag !== undefined) marks += 2;
}
print('megamorphic-stores ' + total + ' ' + marks);
