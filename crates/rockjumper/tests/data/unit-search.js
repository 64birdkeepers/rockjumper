// `indexOf` and `includes` of one unit, searched in place in a short flat narrow string, and every
// other string and needle left to the call, with the answer used as a number.
var unitSearchResult = (function () {
    var strings = ['', 'a', 'a=1&b=2', 'abcdefghijklmnop', 'abcdefghijklmnopq', 'café=1',
        'x'.repeat(40) + ';', 'naïve ☃ snow', '😀;x', 'tail;'];
    var needles = ['a', '&', ';', 'p', 'q', 'é', '☃', '', 'b=', 'zz', '\ud83d', 'x'];
    function search(string, needle, round) {
        var pieces = round % 3 === 0 ? string.split('').join('') : string;
        // A string made by joining two halves, a rope until something flattens it.
        var rope = round % 5 === 0 && string.length > 1 ?
            string.slice(0, 1) + string.slice(1) : pieces;
        return (rope.indexOf(needle) + 1) * 7 + (rope.includes(needle) ? 3 : 0);
    }
    var acc = 0, text = '';
    for (var round = 0; round < 3000; round++) {
        for (var s = 0; s < strings.length; s++) {
            for (var n = 0; n < needles.length; n++) {
                acc = (acc * 31 + search(strings[s], needles[n], round)) % 1000000007;
            }
        }
    }
    for (var s = 0; s < strings.length; s++) text += strings[s].indexOf(';') + ',';
    return acc + ' ' + text;
})();
