// A store site over many layouts that each hold the name, written in place where the shared table
// says it may be.
function make(n) {
    var made = {};
    for (var i = 0; i < n; i++) made['f' + i] = i;
    made.tag = 0;
    return made;
}
function put(o, v) { o.tag = v; }
function get(o) { return o.tag; }

var things = [];
for (var s = 0; s < 30; s++) things.push(make(s + 1));

var wrong = 0;
for (var turn = 0; turn < 150000; turn++) {
    var held = things[turn % things.length];
    put(held, turn);
    if (get(held) !== turn) wrong++;
}

// Frozen, and read-only, the write is silently dropped outside strict mode.
var frozen = Object.freeze(make(3));
put(frozen, 9);
var readOnly = make(4);
Object.defineProperty(readOnly, 'tag', { value: 1, writable: false });
put(readOnly, 7);

// An accessor of the same name on the receiver itself, and one inherited.
var ran = 0;
var ownSetter = make(5);
Object.defineProperty(ownSetter, 'tag', { set: function (v) { ran += v; }, configurable: true });
put(ownSetter, 5);
function Held() {}
Object.defineProperty(Held.prototype, 'tag', { set: function (v) { ran += v * 10; }, configurable: true });
var inherited = new Held();
put(inherited, 2);

// A receiver that answers for itself, an array whose `length` is its own business, and a
// prototype object, whose slots forms bake against.
var proxied = new Proxy(make(6), { set: function (t, k, v) { t[k] = v * 2; return true; } });
put(proxied, 3);
var array = [1, 2, 3];
array.tag = 0;
put(array, 4);
var proto = make(7);
var child = Object.create(proto);
put(proto, 8);

// And a strict store to a read-only field, which throws. The same site writes the ordinary
// layouts first, so the throw comes out of a compiled body with a learned site.
function putStrict(o, v) { 'use strict'; o.tag = v; }
for (var hot = 0; hot < 150000; hot++) putStrict(things[hot % things.length], hot);
var threw = '';
try {
    putStrict(readOnly, 11);
} catch (e) {
    threw = e.constructor.name;
}

print('megamorphic-store ' + wrong + ' ' + frozen.tag + ' ' + readOnly.tag + ' ' + ran + ' '
    + proxied.tag + ' ' + array.tag + ' ' + proto.tag + ' ' + child.tag + ' ' + threw);
