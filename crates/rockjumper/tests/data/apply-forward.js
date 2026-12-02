// `f.apply(t, arguments)` and `f.apply(t, array)` in compiled code, every argument count and list
// kind, coerced `this`, throwing and replaced callees.
var applyForwardResult = (function () {
    var out = [];
    function joined() { 'use strict'; return this === undefined ? 'u' : typeof this === 'object' ? 'o' : String(this); }
    function count() { var s = arguments.length + ':'; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
    function sloppyThis() { return this === globalThis ? 'g' : this; }
    function wrap(f) { return function () { return f.apply(this, arguments); }; }
    function wrapStrict(f) { return function () { 'use strict'; return f.apply(this, arguments); }; }
    function wrapTo(f, t) { return function () { return f.apply(t, arguments); }; }
    function throwing() { throw new Error('thrown ' + arguments.length); }
    class Klass {}
    var w = wrap(count), ws = wrapStrict(count), wt = wrapTo(joined, 7), wg = wrapTo(sloppyThis, undefined);
    var wthrow = wrap(throwing), wbad = wrap(42), wklass = wrap(Klass);
    var acc = 0;
    for (var round = 0; round < 3000; round++) {
        var n = round % 21, args = [];
        for (var i = 0; i < n; i++) args.push(i * 3 + round % 5);
        var a = w.apply(null, args), b = ws.apply(null, args);
        if (a !== b) return 'forwarded counts differ: ' + a + ' against ' + b;
        acc = (acc * 31 + a.length + a.charCodeAt(a.length - 1)) % 1000000007;
        if (wt(1, 2) !== '7') return 'this not forwarded: ' + wt(1, 2);
        if (wg() !== 'g') return 'sloppy this not coerced';
        try { wthrow(1, 2, 3); return 'no throw'; } catch (e) { if (e.message !== 'thrown 3') return 'wrong throw ' + e.message; }
        try { wbad(1); return 'called a number'; } catch (e) { if (!(e instanceof TypeError)) return 'not a TypeError: ' + e; }
        try { wklass(); return 'called a class'; } catch (e) { if (!(e instanceof TypeError)) return 'class: ' + e; }
    }
    out.push(acc);
    // `apply` replaced after the wrapper was compiled, the replacement runs.
    var saved = Function.prototype.apply;
    Function.prototype.apply = function (t, list) { return 'replaced ' + list.length; };
    var replaced = w(1, 2);
    Function.prototype.apply = saved;
    out.push(replaced, w(1, 2));
    // A sloppy function's parameters are mapped onto `arguments`, a written one is forwarded as
    // written.
    function mapped(a, b) { a = 10; return count.apply(this, arguments); }
    function mappedLater(a) { var r = count.apply(this, arguments); a = 5; return r + '/' + count.apply(this, arguments); }
    for (var i = 0; i < 2000; i++) { var m = mapped(1, 2), l = mappedLater(1, 2); }
    out.push(m, l);
    // `f.apply(t, array)`, packed arrays of every length either side of what is passed in place,
    // holey ones, array-likes, a typed array, and an array the callee grows while it is applied.
    function viaArray(list) { return count.apply(null, list); }
    function viaProbe(list) { return probe.apply(null, list); }
    function probe(a, b, c) { return b === undefined && typeof b === 'undefined' && arguments.length === 3 && [b].indexOf(undefined) === 0 ? 'u' : 'bad'; }
    var shapes = 0;
    for (var round = 0; round < 3000; round++) {
        var n = round % 21, list = [];
        for (var i = 0; i < n; i++) list.push(round % 3 === 0 ? i + 0.5 : round % 3 === 1 ? i : 'v' + i);
        var r = viaArray(list);
        shapes = (shapes * 31 + r.length + r.charCodeAt(r.length - 1)) % 1000000007;
        var holey = [1, , 3];
        if (viaArray(holey) !== '3:1undefined3') return 'holey ' + viaArray(holey);
        if (viaProbe(holey) !== 'u' || viaProbe([0, , 2]) !== 'u' || viaProbe([0, 1, 2]) !== 'bad') return 'a hole passed as it is';
        if (viaArray({ length: 2, 0: 'a', 1: 'b' }) !== '2:ab') return 'array-like';
        if (viaArray(new Int8Array([4, 5])) !== '2:45') return 'typed';
    }
    var grown = [1, 2, 3];
    Array.prototype.push.apply(grown, grown);
    out.push(shapes, grown.join(''));
    var got = out.join(' ');
    var want = '353408372 replaced 2 2:12 2:102 2:12/2:52 601439656 123123';
    return got === want ? 'forward ok' : 'forward wrong: ' + got;
})();
