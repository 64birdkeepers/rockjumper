// `indexOf`, `lastIndexOf` and `includes` over dense runs, most pairs settled by comparing eight
// bytes.
function show(v) { return v === undefined ? 'u' : String(v); }

var numbers = [];
for (var i = 0; i < 40; i++) numbers.push(i);
var doubles = [0.5, 1.5, -0, 0, NaN, Infinity, -Infinity, 2, 2.0];
var words = [];
for (var w = 0; w < 40; w++) words.push('name' + w);
var mixed = [1, '1', true, null, undefined, {}, [], 0, -0, NaN];
var objects = [{}, {}, {}];
var bigs = [1n, 2n, 3n, 0n];

var out = '';
function ask(a, x, from) {
    out += show(a.indexOf(x, from)) + ',' + show(a.lastIndexOf(x, from)) + ',' + (from === undefined ? a.includes(x) : a.includes(x, from)) + ' ';
}

// Warm the sites so the compiled callers are hot when the answers are taken.
for (var round = 0; round < 400; round++) {
    out = '';
    ask(numbers, 0); ask(numbers, 39); ask(numbers, 40); ask(numbers, -1); ask(numbers, '7');
    ask(numbers, 7, 8); ask(numbers, 7, -35); ask(numbers, 7, 100); ask(numbers, 7, -100);
    ask(doubles, 0); ask(doubles, -0); ask(doubles, NaN); ask(doubles, Infinity); ask(doubles, 2);
    ask(words, 'name0'); ask(words, 'name39'); ask(words, 'nope'); ask(words, 'name0', 1);
    ask(mixed, 1); ask(mixed, '1'); ask(mixed, true); ask(mixed, null); ask(mixed, undefined);
    ask(mixed, 0); ask(mixed, -0); ask(mixed, NaN);
    ask(objects, objects[1]); ask(objects, {});
    ask(bigs, 2n); ask(bigs, 0n); ask(bigs, 2);
}

// Strings that are ropes until something looks at them, which is the shape the fast comparison
// cannot answer for until the first search has laid them out.
var ropes = [];
for (var r = 0; r < 20; r++) ropes.push('pre' + r + 'post');
var ropeOut = '';
for (var again = 0; again < 3; again++) {
    ropeOut += ropes.indexOf('pre7post') + ',' + ropes.lastIndexOf('pre19post') + ',' + ropes.includes('pre0post') + ' ';
}

// Holes, skipped by `indexOf`, visited by `includes`.
var holes = [1, , 3, , 5];
var holeOut = holes.indexOf(undefined) + ',' + holes.includes(undefined) + ',' + holes.indexOf(3) + ',' + holes.lastIndexOf(5) + ' ';
holes.length = 8;
holeOut += holes.indexOf(undefined) + ',' + holes.includes(undefined) + ' ';

// A hole the prototype answers for, which is why a hole stops the fast walk.
Array.prototype[1] = 'from the prototype';
var inherited = [0, , 2];
holeOut += inherited.indexOf('from the prototype') + ',' + inherited.includes('from the prototype') + ',' + inherited.includes(undefined) + ' ';
delete Array.prototype[1];

// A length longer than the elements, and one shorter.
var longer = [1, 2, 3];
longer.length = 6;
var shorter = [1, 2, 3, 4, 5];
shorter.length = 2;
holeOut += longer.indexOf(undefined) + ',' + longer.includes(undefined) + ',' + shorter.indexOf(3) + ',' + shorter.includes(3) + ' ';

// Sparse, frozen, and an array-like that is not an array at all.
var sparse = [];
sparse[0] = 'a'; sparse[1000000] = 'b';
var frozen = Object.freeze([1, 2, 3]);
var like = { length: 4, 0: 'x', 1: 'y', 2: 'z' };
var others = sparse.indexOf('b') + ',' + sparse.includes('b') + ',' + frozen.indexOf(2) + ',' + frozen.includes(9) + ',';
others += Array.prototype.indexOf.call(like, 'z') + ',' + Array.prototype.includes.call(like, undefined) + ',';
others += Array.prototype.lastIndexOf.call(like, 'x') + ' ';
others += Array.prototype.indexOf.call('hello', 'l') + ',' + Array.prototype.includes.call('hello', 'l') + ' ';

// A `fromIndex` whose conversion runs a program, which must happen before anything is read.
var events = '';
var watcher = { valueOf: function () { events += 'V'; return 1; } };
others += numbers.indexOf(5, watcher) + ',' + events + ' ';

// An empty array, and a search on one element.
others += [].indexOf(1) + ',' + [].includes(1) + ',' + [].lastIndexOf(1) + ',' + [7].indexOf(7) + ' ';

print('index-search ' + out);
print(ropeOut + '| ' + holeOut + '| ' + others);
