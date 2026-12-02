// The built-ins compiled code inlines as twins (`builtins::twins`), with every way out of a twin,
// checked by hand.
var twinsResult = (function () {
    function check(got, want, what) {
        if (got !== want) throw Error(what + ': ' + got + ' !== ' + want);
    }
    function add(p, c) { return p + c; }
    function twice(x) { return x * 2; }
    class Bag extends Array {}

    function round(n) {
        var packed = [1, 2, 3, 4, 5, 6, 7, 8];
        var holey = [1, , 3, , 5];
        var doubles = [0.5, 1.5, 2.5];
        var objects = [{ v: 1 }, { v: 2 }, { v: 3 }];
        var s = 0;
        packed.forEach(function (x, i, a) { s += x * i + (a === packed ? 1 : 0); });
        check(s, 176, 'forEach');
        check(packed.map(function (x) { return x + n; }).join(), packed.map(function (x) { return String(x + n); }).join(), 'map');
        check(packed.map(twice).length, 8, 'map by name');
        check(holey.map(twice).join(), '2,,6,,10', 'map holes');
        check(1 in holey.map(twice), false, 'map keeps holes');
        check(packed.filter(function (x) { return x & 1; }).join(), '1,3,5,7', 'filter');
        check(holey.filter(function () { return true; }).length, 3, 'filter holes');
        check(packed.some(function (x) { return x > 7; }), true, 'some');
        check(holey.every(function (x) { return x !== undefined; }), true, 'every skips holes');
        check(holey.find(function (x) { return x === undefined; }), undefined, 'find visits holes');
        check(holey.findIndex(function (x) { return x === undefined; }), 1, 'findIndex');
        check(holey.findLast(function (x) { return x > 1; }), 5, 'findLast');
        check(holey.findLastIndex(function (x) { return x === undefined; }), 3, 'findLastIndex');
        check(packed.reduce(add), 36, 'reduce');
        check(packed.reduce(add, n), 36 + n, 'reduce with an initial value');
        check(holey.reduce(add), 9, 'reduce holes');
        check(packed.reduceRight(function (p, c) { return p + '' + c; }), '87654321', 'reduceRight');
        check(doubles.reduce(add, 0), 4.5, 'reduce doubles');
        check(doubles.map(function (x) { return x * 2; }).join(), '1,3,5', 'map doubles');
        check(objects.map(function (o) { return o.v; }).reduce(add), 6, 'objects');
        // The callback reshapes the array it is walking, shorter, longer, a hole made.
        var shrink = [1, 2, 3, 4, 5], seen = [];
        shrink.forEach(function (x, i) { if (i === 1) shrink.length = 3; seen.push(x); });
        check(seen.join(), '1,2,3', 'shrunk under forEach');
        var grow = [1, 2], count = 0;
        grow.forEach(function (x) { if (grow.length < 6) grow.push(x); count++; });
        check(count, 2, 'grown under forEach');
        var holed = [1, 2, 3, 4], got = [];
        holed.forEach(function (x, i) { if (i === 0) delete holed[2]; got.push(x); });
        check(got.join(), '1,2,4', 'hole made under forEach');
        // The callback widens the kind of the array it is walking and of the one it makes.
        var ints = [1, 2, 3];
        check(ints.map(function (x, i) { if (i === 1) ints[2] = 3.5; return x; }).join(), '1,2,3.5', 'widened under map');
        check([1, 2, 3].map(function (x) { return x === 2 ? 'two' : x; }).join(), '1,two,3', 'map widens its answer');
        // A callback that throws, caught around the twin.
        var thrown = 0;
        try { packed.forEach(function (x) { if (x === 4) throw 'four'; thrown++; }); } catch (e) { check(e, 'four', 'thrown'); }
        check(thrown, 3, 'thrown after three');
        // No function, no elements, a receiver that is no array.
        try { packed.map(n); check(0, 1, 'map of a number'); } catch (e) { check(e instanceof TypeError, true, 'map of a number throws'); }
        try { [].reduce(add); check(0, 1, 'empty reduce'); } catch (e) { check(e instanceof TypeError, true, 'empty reduce throws'); }
        var like = { length: 3, 0: 'a', 1: 'b', 2: 'c' };
        check(Array.prototype.map.call(like, function (c) { return c.toUpperCase(); }).join(''), 'ABC', 'array-like');
        check(Array.prototype.map.call('xy', function (c) { return c + c; }).join(''), 'xxyy', 'string receiver');
        check(Bag.from([1, 2, 3]).map(twice) instanceof Bag, true, 'species');
        check([7].map(function () { return this.k; }, { k: n }).join(), String(n), 'thisArg');
        return 'ok';
    }
    for (var n = 0; n < 60; n++) round(n);
    return 'twins ok';
})();
