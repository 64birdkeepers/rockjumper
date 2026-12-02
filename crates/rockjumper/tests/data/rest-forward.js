// A rest parameter handed on whole as the caller's words or the inlined argument nodes, short
// calls, throws and lost bets.
var restForwardResult = (function () {
    function count() { var s = arguments.length + ':'; for (var i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
    function wrap(...args) { return count(...args); }
    function skip(x, ...rest) { return count(...rest) + '|' + x; }
    function deep(...args) { return wrap(...args); }
    function thrower() { throw new Error('t' + arguments.length); }
    function wrapThrow(...args) { return thrower(...args); }
    function wrapBad(...args) { return (0, args.length > 2 ? 42 : count)(...args); }
    function read(...args) { var f = count(...args); return f + args.length; }
    function add(a, b) { return a + b; }
    function sum(...args) { return add(...args); }
    var acc = 0, text = '';
    for (var round = 0; round < 3000; round++) {
        var n = round % 6;
        var args = [];
        for (var i = 0; i < n; i++) args.push(i + round % 3);
        text = wrap.apply(null, args) + skip.apply(null, args) + deep.apply(null, args) + read.apply(null, args);
        acc += text.length;
        try { wrapThrow.apply(null, args); } catch (e) { acc += e.message.length; }
        try { acc += wrapBad.apply(null, args).length; } catch (e) { acc += 100; }
        acc += sum(round, round === 2500 ? 'x' : 1).length || 0;
    }
    var got = acc + ' ' + text;
    var want = '225005 5:234564:3456|25:234565:234565';
    return got === want ? 'rest ok' : 'rest wrong: ' + got;
})();
