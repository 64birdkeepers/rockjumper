// `slice`, `substring` and `a + b` over every string kind compiled code makes in place or leaves to
// the engine.
var stringCellsResult = (function () {
    function check(got, want, what) {
        if (got !== want) throw Error(what + ': ' + JSON.stringify(got) + ' !== ' + JSON.stringify(want));
    }
    // A unit at a time, what the pieces must spell.
    function spell(s, from, to) {
        var out = '';
        for (var i = from; i < to; i++) out += String.fromCharCode(s.charCodeAt(i));
        return out;
    }
    function codes(s) {
        var out = [];
        for (var i = 0; i < s.length; i++) out.push(s.charCodeAt(i));
        return out.join(',');
    }
    function sliceBounds(length, a, b) {
        if (a < 0) a = Math.max(length + a, 0); else a = Math.min(a, length);
        if (b === undefined) b = length;
        else if (b < 0) b = Math.max(length + b, 0); else b = Math.min(b, length);
        return [a, Math.max(a, b)];
    }
    function substringBounds(length, a, b) {
        if (b === undefined) b = length;
        a = Math.min(Math.max(a, 0), length);
        b = Math.min(Math.max(b, 0), length);
        return a <= b ? [a, b] : [b, a];
    }
    function slice2(s, a, b) { return s.slice(a, b); }
    function slice1(s, a) { return s.slice(a); }
    function substring2(s, a, b) { return s.substring(a, b); }
    function substring1(s, a) { return s.substring(a); }
    function join(a, b) { return a + b; }

    var base = 'abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ-_+=!@#$%^&*()[]{}<>?/|~';
    var wide = 'αβγδεζηθικλμνξοπρστυφχψω' + base;
    var view = ('<<' + base + base + '>>').slice(2, -2);
    var long = 'x'.repeat(9000) + base + 'y'.repeat(9000);
    function rope(n) { return base + n + base; }
    var subjects = [base, wide, view, long, 'ab', 'a', ''];
    var bounds = [0, 1, 2, 3, 7, 8, 9, 15, 16, 23, 24, 25, 40, 63, 64, 65, 70, 100, 9001, -1, -2, -9, -24, -64, -100, -100000, 100000];

    var kept = [];
    function round(n) {
        var subject = n % 5 === 4 ? rope(n) : subjects[n % subjects.length];
        var length = subject.length;
        for (var i = 0; i < bounds.length; i++) {
            var a = bounds[i], b = bounds[(i * 7 + n) % bounds.length];
            var want = sliceBounds(length, a, b);
            check(slice2(subject, a, b), spell(subject, want[0], want[1]), 'slice(' + a + ', ' + b + ')');
            want = sliceBounds(length, a, undefined);
            check(slice1(subject, a), spell(subject, want[0], want[1]), 'slice(' + a + ')');
            want = substringBounds(length, a, b);
            check(substring2(subject, a, b), spell(subject, want[0], want[1]), 'substring(' + a + ', ' + b + ')');
            want = substringBounds(length, a, undefined);
            check(substring1(subject, a), spell(subject, want[0], want[1]), 'substring(' + a + ')');
        }
        // Joins of every length around the thresholds, at both widths.
        for (var l = 0; l < 30; l += 1 + (l >> 3)) {
            for (var r = 0; r < 70; r += 1 + (r >> 2)) {
                var left = slice2(base, n % 7, n % 7 + l), right = slice2(n & 1 ? base : wide, 3, 3 + r);
                var joined = join(left, right);
                check(joined.length, left.length + right.length, 'join length ' + l + '+' + r);
                check(codes(joined), codes(left) + (left && right ? ',' : '') + codes(right), 'join ' + l + '+' + r);
                if ((l * 31 + r + n) % 97 === 0) kept.push(['join', joined, left, right]);
            }
        }
        // Two canonical names joined, the name they spell.
        var key = join('visit', n & 1 ? 'Call' : 'Name');
        check(key, n & 1 ? 'visitCall' : 'visitName', 'a name');
        var visitor = { visitCall: 1, visitName: 2 };
        check(visitor[key], n & 1 ? 1 : 2, 'a name as a key');
        // Ropes of ropes, laid out by the reads that follow.
        var built = '';
        for (var k = 0; k < 12; k++) built = join(built, slice2(base, k, k + 5 + (n % 3)));
        check(built.length, 12 * (5 + (n % 3)), 'a rope of pieces');
        check(built.charCodeAt(built.length - 1), base.charCodeAt(11 + 4 + (n % 3)), 'the rope laid out');
        // A piece as a key, and a piece equal to a canonical string.
        var piece = slice2('prototype-ish', 0, 9);
        var holder = {};
        holder[piece] = n;
        check(holder.prototype, n, 'a piece as a key');
        check(piece === 'prototype', true, 'a piece equal to a name');
        if (n % 13 === 0) kept.push(['piece', piece, built, key, n]);
        return 'ok';
    }
    for (var n = 0; n < 160; n++) round(n);
    // What was kept is still what it was, after every collection the loop asked for.
    check(kept.length > 20, true, 'enough kept');
    for (var i = 0; i < kept.length; i++) {
        var entry = kept[i];
        if (entry[0] === 'join') {
            check(codes(entry[1]), codes(entry[2]) + (entry[2] && entry[3] ? ',' : '') + codes(entry[3]), 'kept join ' + i);
            check(entry[1] === entry[2] + entry[3], true, 'kept join equal to a new one ' + i);
        } else {
            var m = entry[4];
            check(entry[1], 'prototype', 'kept piece ' + i);
            check(entry[2].length, 12 * (5 + (m % 3)), 'kept rope ' + i);
            check(entry[3], m & 1 ? 'visitCall' : 'visitName', 'kept name ' + i);
        }
    }
    // A join too long to be a string throws where it is made.
    var doubled = 'x', threw = false;
    try {
        for (var d = 0; d < 40; d++) doubled = join(doubled, doubled);
    } catch (error) {
        threw = error instanceof RangeError;
    }
    check(threw, true, 'a join too long');
    check(doubled.length, 1 << 28, 'the longest join made');
    return 'cells ok';
})();
