// A name absent from the whole chain read at a polymorphic site, the remembered absence guarded by
// the prototype generation.
function make(fields) {
    var made = {};
    for (var i = 0; i < fields; i++) made['f' + i] = i;
    return made;
}
function read(o) { return o.missing; }
function readTwo(o) { return o.absent; }

var shapes = [];
for (var s = 0; s < 40; s++) shapes.push(make(s + 1));

// Hot enough that the site is compiled and megamorphic, and every read is the table's.
var wrong = 0;
for (var turn = 0; turn < 120000; turn++) {
    var held = shapes[turn % shapes.length];
    if (read(held) !== undefined) wrong++;
    if (readTwo(held) !== undefined) wrong++;
}

// The name arrives on a prototype every one of them inherits from, every site must see it.
Object.prototype.missing = 'proto';
var seen = '';
for (var after = 0; after < 400; after++) seen = read(shapes[after % shapes.length]);
delete Object.prototype.missing;

// And on the receiver itself, which changes its layout rather than the generation.
shapes[3].absent = 'own';
var own = readTwo(shapes[3]);
var others = readTwo(shapes[4]);

// An absence under a getter that the chain gains later, the answer is what the getter returns.
var count = 0;
Object.defineProperty(Object.prototype, 'missing', { configurable: true, get: function () { count++; return 'got'; } });
var through = read(shapes[7]);
delete Object.prototype.missing;
var gone = read(shapes[7]);

// A receiver that answers for itself shares the layout of a plain object and none of its
// behaviour, the table must never speak for it.
var proxied = new Proxy({}, { get: function (target, name) { return name === 'missing' ? 'trapped' : undefined; } });
var trapped = read(proxied);

print('absent-property ' + wrong + ' ' + seen + ' ' + own + ' ' + others + ' ' + through + ' ' + count + ' ' + gone + ' ' + trapped);
