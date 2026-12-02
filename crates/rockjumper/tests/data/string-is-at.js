// `startsWith` and `endsWith` over every string kind compiled code answers in place or leaves to
// the engine.
var stringIsAtResult = (function () {
    function check(got, want, what) {
        if (got !== want) throw Error(what + ': ' + got + ' !== ' + want);
    }
    function starts(s, t) { return s.startsWith(t); }
    function ends(s, t) { return s.endsWith(t); }
    var long = 'x'.repeat(9000) + 'tail';
    var view = ('<<' + 'abcdefghij'.repeat(10) + '>>').slice(2, -2);
    function round(n) {
        var word = 'identifier' + (n & 1 ? '' : 's');
        check(starts(word, 'ident'), true, 'starts');
        check(starts(word, 'idenT'), false, 'starts, last byte differs');
        check(starts(word, 'xdent'), false, 'starts, first byte differs');
        check(ends(word, n & 1 ? 'fier' : 'fiers'), true, 'ends');
        check(ends(word, 'fie'), false, 'ends, shifted');
        check(starts('ab', 'abc'), false, 'needle longer');
        check(ends('ab', 'zab'), false, 'needle longer at the end');
        check(starts(word, ''), true, 'empty needle');
        check(ends(word, ''), true, 'empty needle at the end');
        check(starts(word, word), true, 'itself');
        var rope = 'abcdefghijklmnopqrstuvwxyz' + n + 'abcdefghijklmnopqrstuvwxyz';
        check(starts(rope, 'abcdef'), true, 'rope');
        check(ends(rope, 'xyz'), true, 'rope at the end');
        check(starts('あいabc', 'あ'), true, 'wide');
        check(ends('abcい', 'cい'), true, 'wide at the end');
        check(starts('abc', 'あ'), false, 'wide needle');
        check(starts(view, 'abcdefghij'), true, 'view');
        check(ends(view, 'hij'), true, 'view at the end');
        check(ends(view, '>'), false, 'view ends before the parent does');
        check(ends(long, 'tail'), true, 'long');
        check(starts(long, 'xxx'), true, 'long at the start');
        check(starts(long, 'xxy'), false, 'long, differs');
        return 'ok';
    }
    for (var n = 0; n < 300; n++) round(n);
    return 'is-at ok';
})();
