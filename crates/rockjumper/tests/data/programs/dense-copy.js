// Slices of dense runs inheriting their all-integer promise, each run hot with sources that are and
// are not all integers.
function sum(a) {
    var total = 0;
    for (var i = 0; i < a.length; i++) total += a[i];
    return total;
}
function text(a) { return a.join('|'); }

var ints = [];
for (var i = 0; i < 64; i++) ints.push(i * 3 - 90);
var doubles = [];
for (var d = 0; d < 64; d++) doubles.push(d + 0.5);
var mixed = [];
for (var m = 0; m < 64; m++) mixed.push(m % 4 === 0 ? 'x' + m : m);
var holed = [1, 2, , 4, , 6, 7, 8];
var big = [];
for (var b = 0; b < 64; b++) big.push(b === 32 ? 2147483648 : b);
var negZero = [0, -0, 1, -1];

var out = '';
for (var round = 0; round < 3000; round++) {
    out = '';
    // Whole and partial copies of each, summed through a compiled loop and then read as text.
    var sources = [ints, doubles, mixed, holed, big, negZero];
    for (var s = 0; s < sources.length; s++) {
        var a = sources[s];
        var whole = a.slice();
        var part = a.slice(8, 40);
        var tail = a.slice(-5);
        var none = a.slice(3, 3);
        out += sum(whole) + ',' + sum(part) + ',' + sum(tail) + ',' + sum(none) + ';';
        out += text(part) + ';';
        // Writing a non-integer into a copy that was all integers must widen it.
        var widened = a.slice(0, 8);
        widened[2] = 1.25;
        out += sum(widened) + ',' + text(widened) + ';';
        // And writing an integer into one that was not must not narrow it.
        var kept = a.slice(0, 8);
        kept[1] = 7;
        out += sum(kept) + ',' + text(kept) + ';';
        // Growing a copy past its run.
        var grown = a.slice(0, 4);
        grown.push(1000);
        grown[9] = 'far';
        out += sum(grown) + ',' + grown.length + ';';
    }
}

// A slice whose source is a subclass, frozen, or has a species, none of which takes the fast path.
class Mine extends Array {}
var sub = Mine.from([1, 2, 3, 4]);
var frozen = Object.freeze([1, 2, 3, 4]);
var speciesed = [1, 2, 3, 4];
speciesed.constructor = function () { return { 0: 'made', length: 1 }; };
var odd = text(sub.slice(1)) + ';' + (sub.slice(1) instanceof Mine) + ';' + text(frozen.slice(1)) + ';';
odd += Array.isArray(speciesed.slice(1)) + ';';

// A length that does not match the run, which is the other reason the fast path stands aside.
var shortRun = [1, 2, 3];
shortRun.length = 6;
odd += text(shortRun.slice()) + ';' + shortRun.slice().length + ';';

print('dense-copy ' + out);
print(odd);
