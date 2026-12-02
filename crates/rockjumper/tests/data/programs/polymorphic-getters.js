// One site reading a name every class defines a getter for, the commonest megamorphic read.
function makeKind(n, extra) {
    function Kind(v) { this.v = v; for (var i = 0; i < extra; i++) this['f' + i] = i; }
    Object.defineProperty(Kind.prototype, 'tag', { get: function() { return this.v * 2 + n; }, configurable: true });
    Object.defineProperty(Kind.prototype, 'twice', { get: function() { return this.tag + this.tag; } });
    return Kind;
}
var kinds = [];
for (var k = 0; k < 14; k++) kinds.push(makeKind(k, k % 5));
var things = [];
for (var at = 0; at < kinds.length; at++) things.push(new kinds[at](at + 1));

// The one site, through which every layout is read.
function tagOf(thing) { return thing.tag; }
function twiceOf(thing) { return thing.twice; }

var total = 0;
for (var round = 0; round < 200000; round++) {
    for (var i = 0; i < things.length; i++) {
        total = (total + tagOf(things[i]) + twiceOf(things[i])) & 0x3FFFFFFF;
    }
}

// A getter on a prototype that is then *replaced*, the generation moves and every remembered
// answer has to be forgotten.
var swapped = 0;
for (var again = 0; again < 200; again++) {
    Object.defineProperty(kinds[3].prototype, 'tag', { get: function() { return 1000 + this.v; }, configurable: true });
    for (var j = 0; j < things.length; j++) swapped = (swapped + tagOf(things[j])) & 0x3FFFFFFF;
    Object.defineProperty(kinds[3].prototype, 'tag', { get: function() { return this.v * 2 + 3; }, configurable: true });
    for (var m = 0; m < things.length; m++) swapped = (swapped + tagOf(things[m])) & 0x3FFFFFFF;
}

// A getter that throws, and one that is shadowed by an own property.
var caught = 0;
function Angry() { this.v = 1; }
Object.defineProperty(Angry.prototype, 'tag', { get: function() { throw new Error('no'); } });
var angry = new Angry();
for (var t = 0; t < 2000; t++) {
    try { caught += tagOf(angry); } catch (error) { caught++; }
}
var own = new kinds[5](7);
own.tag = 99;                                   // the getter has no setter, silently ignored
caught += tagOf(own) | 0;
print('polymorphic-getters ' + total + ' ' + swapped + ' ' + caught);
