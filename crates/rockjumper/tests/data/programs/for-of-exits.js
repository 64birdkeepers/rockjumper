// `for…of` entered and left every way, its entry and close done by compiled code.
function sum(iterable) { var t = 0; for (var v of iterable) t += v; return t; }
function firstOver(iterable, bound) { for (var v of iterable) if (v > bound) return v; return -1; }
function upTo(iterable, bound) { var t = 0; for (var v of iterable) { if (v > bound) break; t += v; } return t; }
function throwPast(iterable, bound) {
    try { for (var v of iterable) { if (v > bound) throw new Error('past'); } return 'none'; }
    catch (error) { return error.message; }
}

// An iterator that counts how often it is closed, so an early exit is visible.
var closes = 0;
function counted(values) {
    return { [Symbol.iterator]: function () {
        var at = 0;
        return { next: function () { return at < values.length ? { value: values[at++], done: false } : { value: undefined, done: true }; },
                 return: function () { closes++; return { done: true }; } };
    } };
}
// And one with no `return` at all, which is what an array's iterator is.
function bare(values) {
    return { [Symbol.iterator]: function () {
        var at = 0;
        return { next: function () { return at < values.length ? { value: values[at++], done: false } : { value: undefined, done: true }; } };
    } };
}

var numbers = [1, 2, 3, 4, 5, 6, 7, 8];
var total = 0;
for (var round = 0; round < 60000; round++) {
    total += sum(numbers) + sum(counted(numbers)) + sum(bare(numbers));
    total += firstOver(numbers, 5) + firstOver(counted(numbers), 5) + firstOver(bare(numbers), 5);
    total += upTo(numbers, 4) + upTo(counted(numbers), 4) + upTo(bare(numbers), 4);
    total = total & 0x3FFFFFFF;
}
var thrown = '';
for (var again = 0; again < 2000; again++) {
    thrown = throwPast(counted(numbers), 3) + ' ' + throwPast(numbers, 3) + ' ' + throwPast(numbers, 99);
}

// A string, a Map, a Set and a generator, which have iterators of their own.
function join(iterable) { var out = ''; for (var v of iterable) out += v; return out; }
function* upto(n) { for (var i = 0; i < n; i++) yield i; }
var others = '';
for (var k = 0; k < 20000; k++) {
    others = join('abc') + join(new Set([1, 2, 3])) + join(upto(4)) + join(new Map([[1, 2]]).keys());
}
// Destructuring, which opens an iterator and closes it early by construction.
var pairs = 0;
for (var m = 0; m < 20000; m++) { var [one, two] = numbers; pairs += one + two; }
// And an iterable that is not one, which must still throw.
var refused = '';
try { sum(7); } catch (error) { refused = error.constructor.name; }
print('for-of-exits ' + total + ' ' + closes + ' ' + thrown + ' ' + others + ' ' + pairs + ' ' + refused);
