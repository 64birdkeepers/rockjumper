// One site reading a getter each class defines for itself, called from where the shared table
// remembers it.
class Base { get tag() { return 'base'; } }
var kinds = [];
for (var i = 0; i < 24; i++) {
    var made = class extends Base {};
    (function (k, n) {
        Object.defineProperty(k.prototype, 'tag', { get: function () { return 'k' + n; }, configurable: true });
    })(made, i);
    kinds.push(made);
}
var things = kinds.map(function (K) { return new K(); });
function read(o) { return o.tag; }

var wrong = 0;
for (var turn = 0; turn < 200000; turn++) {
    var held = things[turn % things.length];
    if (read(held) !== 'k' + (turn % things.length)) wrong++;
}

// Replaced on one prototype, that one changes and the others do not.
Object.defineProperty(kinds[3].prototype, 'tag', { get: function () { return 'changed'; }, configurable: true });
var changed = read(things[3]) + ',' + read(things[4]);

// Removed from one prototype, the read falls through to the base class's own getter.
delete kinds[5].prototype.tag;
var fallen = read(things[5]);

// An own accessor on the receiver, which is not an inherited one.
Object.defineProperty(things[6], 'tag', { get: function () { return 'own'; }, configurable: true });
var own = read(things[6]);

// A plain data property of the same name, and a setter-only accessor, which reads `undefined`.
var plain = { tag: 'plain' };
var setterOnly = {};
Object.defineProperty(setterOnly, 'tag', { set: function () {}, configurable: true });
var others = read(plain) + ',' + read(setterOnly);

// A receiver that answers for itself shares a layout with a plain object and none of its
// behaviour, so nothing the table remembers may speak for it.
var trapped = read(new Proxy({}, { get: function () { return 'trapped'; } }));

// A getter that throws, from the same site.
class Bad extends Base { get tag() { throw new Error('nope'); } }
var caught = '';
try { read(new Bad()); } catch (e) { caught = e.message; }

// And a getter that is inherited two levels up, on a receiver of a layout the site has not met.
class Middle extends Base {}
class Leaf extends Middle {}
var deep = read(new Leaf());

print('getter-layouts ' + wrong + ' ' + changed + ' ' + fallen + ' ' + own + ' ' + others + ' ' + trapped + ' ' + caught + ' ' + deep);
