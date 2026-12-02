// `arguments.length` and `arguments[i]` read as the caller's words by compiled code, past the
// count, at odd indices and through mapped parameters.
var argumentsReadsResult = (function () {
    function down() { for (var y = arguments.length, d = Array(y), b = y; b--;) d[b] = arguments[b]; return d; }
    function up() { var args = []; for (var i = 0; i < arguments.length; i++) args[i] = arguments[i]; return args; }
    function first() { return arguments[0]; }
    function third() { return arguments[2]; }
    function at(i) { 'use strict'; return arguments[i]; }
    function strictWritten(a, b) { 'use strict'; a = 'w'; return arguments[0] + arguments[1]; }
    function sloppyMapped(a, b) { a = 'w'; return arguments[0] + arguments[1]; }
    function handedOn() { var s = ''; for (var i = 0; i < arguments.length; i++) s += keep(arguments) + arguments[i]; return s; }
    function keep(list) { list[0] = 'k'; return list.length; }
    function long() { var s = 0; for (var n = 0; n < 20000; n++) s = (s + arguments[n % arguments.length]) | 0; return s; }
    var acc = 0, text = '';
    for (var round = 0; round < 4000; round++) {
        var n = round % 7;
        var a = down.apply(null, [1, 2, 3, 4, 5, 6, 7].slice(0, n)), b = up(round, n, 'x');
        acc = (acc * 31 + a.length + (a[0] | 0) + b.length + (b[0] | 0)) % 1000000007;
        if (first() !== undefined || first(round) !== round) return 'first ' + round;
        if (third(1, 2) !== undefined || third(1, 2, 3) !== 3) return 'third';
        if (at(-1, 5) !== undefined || at(1.5, 9) !== undefined || at('1', 8) !== 8 || at(1, 8) !== 8) return 'index kinds';
        if (strictWritten('a', 'b') !== 'ab') return 'strict ' + strictWritten('a', 'b');
        if (sloppyMapped('a', 'b') !== 'wb') return 'mapped ' + sloppyMapped('a', 'b');
        if (handedOn(1, 2) !== '2k4') return 'handed on ' + handedOn(1, 2);
    }
    text += acc;
    // A read past the count finds what the prototype has there.
    Object.prototype[2] = 'proto';
    var past = third(1) + ',' + up.call(null, 1, 2).length + ',' + first() + ',' + at(2, 7);
    delete Object.prototype[2];
    text += ' ' + past + ' ' + long(3, 4, 5);
    var want = '786851418 proto,2,undefined,proto 79999';
    return text === want ? 'reads ok' : 'reads wrong: ' + text;
})();
