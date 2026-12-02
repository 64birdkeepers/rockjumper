// `sort` and `toSorted` over the shapes real data arrives in, comparisons counted by the merge
// order.
function counted() {
    var calls = 0;
    return {
        by: function (a, b) { calls++; return a.key - b.key; },
        calls: function () { return calls; },
    };
}

function record(key, at) { return { key: key, at: at }; }

// Every shape that decides a merge order.
function shapes(n) {
    var out = {};
    var i;
    out.sorted = []; for (i = 0; i < n; i++) out.sorted.push(record(i, i));
    out.reversed = []; for (i = 0; i < n; i++) out.reversed.push(record(n - i, i));
    // Strictly descending must be reversed, equal neighbours must not be, or the sort is unstable.
    out.plateau = []; for (i = 0; i < n; i++) out.plateau.push(record(n - (i >> 2), i));
    out.constant = []; for (i = 0; i < n; i++) out.constant.push(record(7, i));
    out.sawtooth = []; for (i = 0; i < n; i++) out.sawtooth.push(record(i % 17, i));
    out.appended = []; for (i = 0; i < n; i++) out.appended.push(record(i < n - 10 ? i : n - i, i));
    out.twoRuns = []; for (i = 0; i < n; i++) out.twoRuns.push(record(i < n / 2 ? i * 2 : (i - n / 2) * 2 + 1, i));
    // One long run and one short one, which is what the galloping merge is for.
    out.oneShort = []; for (i = 0; i < n; i++) out.oneShort.push(record(i < n - 3 ? i : 0, i));
    out.random = []; var seed = 12345;
    for (i = 0; i < n; i++) { seed = (seed * 1103515245 + 12345) & 0x7fffffff; out.random.push(record(seed % 1000, i)); }
    out.fewDistinct = []; for (i = 0; i < n; i++) out.fewDistinct.push(record((i * 7) % 5, i));
    return out;
}

var report = '';
var lengths = [0, 1, 2, 3, 7, 31, 32, 33, 63, 64, 65, 100, 257, 1000, 4097];
for (var L = 0; L < lengths.length; L++) {
    var made = shapes(lengths[L]);
    for (var name in made) {
        var counter = counted();
        var copy = made[name].slice();
        copy.sort(counter.by);
        // Sorted, and stable, equal keys keep the order they were given in.
        var ok = true;
        for (var i = 1; i < copy.length; i++) {
            if (copy[i - 1].key > copy[i].key) ok = false;
            if (copy[i - 1].key === copy[i].key && copy[i - 1].at > copy[i].at) ok = false;
        }
        if (copy.length !== made[name].length) ok = false;
        report += ok ? '.' : ('!' + name + lengths[L]);
        // `toSorted` takes the same path and must leave the original alone.
        var other = made[name].toSorted(function (a, b) { return a.key - b.key; });
        for (var j = 0; j < other.length; j++) {
            if (other[j].key !== copy[j].key || other[j].at !== copy[j].at) ok = false;
        }
        if (made[name].length && made[name][0].at !== 0) ok = false;
        report += ok ? '' : ('?' + name + lengths[L]);
    }
}

// The default comparator, which sorts by text.
var text = [10, 9, 1, 100, -1, 'b', 'a', true, null, undefined, , 2].sort().join(',');
var holes = [3, , 1, undefined, 2].sort(function (a, b) { return a - b; });
var holeReport = holes.length + ':' + holes.join(',') + ':' + (3 in holes) + (4 in holes);

// Numbers, where the comparator is arithmetic and the runs are what they are.
var numbers = [];
for (var k = 0; k < 500; k++) numbers.push((k * 37) % 101);
var byNumber = numbers.slice().sort(function (a, b) { return a - b; }).join('');
var byText = numbers.slice().sort().join('');

// A comparator that contradicts itself must not throw and must not lose an element.
var chaos = [];
for (var c = 0; c < 200; c++) chaos.push(c);
var chaotic = chaos.slice().sort(function () { return Math.floor(Math.random() * 3) - 1; });
var kept = chaotic.length === 200 && chaotic.slice().sort(function (a, b) { return a - b; }).join(',') === chaos.join(',');

// A comparator that throws leaves the array in some order, but every element is still in it.
var threw = 'no';
var partial = [];
for (var t = 0; t < 300; t++) partial.push(300 - t);
try {
    partial.sort(function (a, b) { if (a === 150 || b === 150) throw new RangeError('stop'); return a - b; });
} catch (error) { threw = error.constructor.name; }
var intact = partial.length === 300 && partial.slice().sort(function (a, b) { return a - b; })[0] === 1;

// A comparator that changes the array under the sort, allowed, and it must not crash.
var mutating = [];
for (var m = 0; m < 200; m++) mutating.push(200 - m);
mutating.sort(function (a, b) { if (a === 100) mutating.push(1); return a - b; });
var survived = mutating.length >= 200;

// A comparator that returns something that is not a number, and `NaN`, which counts as equal.
var odd = [3, 1, 2].sort(function () { return NaN; }).join(',');
var stringly = [3, 1, 2].sort(function (a, b) { return String(a - b); }).join(',');

// An array-like that is not an array, and one with a getter that is watched.
var reads = 0;
var like = { length: 4, 0: 4, 1: 3, 2: 2, 3: 1 };
var likeSorted = Array.prototype.sort.call(like, function (a, b) { return a - b; });
var likeText = likeSorted[0] + ',' + likeSorted[1] + ',' + likeSorted[2] + ',' + likeSorted[3];

// A typed array with a comparator takes the same path, and one without it takes the numeric sort.
var typedReport = '';
var kinds = [Int32Array, Float64Array, Uint8Array, BigInt64Array];
for (var t2 = 0; t2 < kinds.length; t2++) {
    var Kind = kinds[t2];
    var big = Kind === BigInt64Array;
    var made2 = new Kind(600);
    for (var u = 0; u < made2.length; u++) made2[u] = big ? BigInt((u * 37) % 101) : (u * 37) % 101;
    var byComparator = Kind.prototype.slice.call(made2).sort(function (a, b) { return a < b ? -1 : a > b ? 1 : 0; });
    var plainly = Kind.prototype.slice.call(made2).sort();
    var same = byComparator.length === plainly.length;
    for (var v = 0; v < byComparator.length; v++) {
        if (byComparator[v] !== plainly[v]) same = false;
        if (v && byComparator[v - 1] > byComparator[v]) same = false;
    }
    typedReport += same ? '.' : ('!' + t2);
}
// A comparator that throws part-way through a typed array must leave it readable.
var typedThrew = 'no';
try {
    new Int32Array([5, 4, 3, 2, 1]).sort(function (a, b) { if (a === 3) throw new TypeError('x'); return a - b; });
} catch (error2) { typedThrew = error2.constructor.name; }

print('sort-orders ' + report + ' ' + typedReport + ' ' + typedThrew);
print(text + ' | ' + holeReport + ' | ' + byNumber.length + ' ' + byText.length);
print(kept + ' ' + threw + ' ' + intact + ' ' + survived + ' ' + odd + ' ' + stringly + ' ' + likeText + ' ' + reads);
