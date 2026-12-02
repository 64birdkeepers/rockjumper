// A name a primitive's prototype chain lacks, read at a hot site through one pseudo-layout per
// kind.
function read(v) { return v.isColor; }
function other(v) { return v.isMatrix3; }

var wrong = 0;
for (var turn = 0; turn < 200000; turn++) {
    var held = turn % 5;
    var value = held === 0 ? turn : held === 1 ? turn + 0.5 : held === 2 ? 'x' + turn : held === 3 ? (turn & 1) === 0 : BigInt(turn);
    if (read(value) !== undefined) wrong++;
    if (other(value) !== undefined) wrong++;
}

// The name arrives on one primitive's prototype, that kind sees it and the others do not.
Number.prototype.isColor = 'number';
var arrived = read(7) + ',' + read(1.5) + ',' + read('a') + ',' + read(true) + ',' + read(9n);
delete Number.prototype.isColor;
var gone = read(7);

// On Object.prototype, which every one of them inherits from.
Object.prototype.isMatrix3 = 'object';
var shared = other(7) + ',' + other('a') + ',' + other(true);
delete Object.prototype.isMatrix3;

// A string keeps its own length and indices, which are computed and not stored.
function len(s) { return s.length; }
function at(s) { return s[1]; }
var own = len('abcd') + ',' + at('abcd') + ',' + at('a');

// And a symbol, whose `description` is a getter on its own prototype.
var described = Symbol('tag').description;

print('primitive-absence ' + wrong + ' ' + arrived + ' ' + gone + ' ' + shared + ' ' + own + ' ' + described);
