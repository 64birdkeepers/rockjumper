// `s.match(re)` and regexp literals from compiled code, fresh objects, `lastIndex` of every kind,
// replaced `exec` and methods.
var regexpCallsResult = (function () {
    function first(s) { var m = s.match(/^([a-z]+)(\d*)/); return m ? m[1] + '/' + m[2] + '@' + m.index : 'none'; }
    function all(s) { var m = s.match(/\d+/g); return m ? m.join(',') : 'none'; }
    function literal() { return /x/g; }
    function sticky(re, s) { var m = s.match(re); return (m ? m[0] : '-') + re.lastIndex; }
    function viaCall(x, re) { var m = String.prototype.match.call(x, re); return m[0] + '@' + m.index; }
    function any(s, re) { var m = s.match(re); return m === null ? 'null' : m[0] + (m.index === undefined ? '' : '@' + m.index); }
    var out = [], acc = 0;
    for (var round = 0; round < 3000; round++) {
        var s = 'abc' + round + ' q' + (round * 7);
        var f = first(s), g = all(s);
        acc = (acc * 31 + f.length + g.length + f.charCodeAt(0) + g.charCodeAt(g.length - 1)) % 1000000007;
        var a = literal(), b = literal();
        if (a === b || a.lastIndex !== 0) return 'literal shared';
        a.lastIndex = 5;
        if (literal().lastIndex !== 0) return 'literal state shared';
        var y = /\w/y;
        if (sticky(y, 'ab') !== 'a1' || sticky(y, 'ab') !== 'b2' || sticky(y, 'ab') !== '-0') return 'sticky';
        if (viaCall(12345, /3/) !== '3@2') return 'number receiver ' + viaCall(12345, /3/);
        var odd = /b/;
        odd.lastIndex = { valueOf: function () { acc = (acc + 1) % 1000000007; return 0; } };
        if (any('abc', odd) !== 'b@1') return 'lastIndex object';
        var custom = /c/;
        custom.exec = function () { return ['custom']; };
        if (any('abc', custom) !== 'custom') return 'exec replaced';
        if (any('abc', 'b') !== 'b@1') return 'string pattern';
    }
    out.push(acc);
    var saved = String.prototype.match;
    String.prototype.match = function () { return ['replaced']; };
    out.push(first('abc1'));
    String.prototype.match = saved;
    out.push(first('abc1'), all('a1b22c333'));
    var got = out.join(' ');
    var want = '539192931 undefined/undefined@undefined abc/1@0 1,22,333';
    return got === want ? 'regexp calls ok' : 'regexp calls wrong: ' + got;
})();
