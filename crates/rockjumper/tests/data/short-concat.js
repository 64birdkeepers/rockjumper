var shortConcatResult = (function () {
    function join(a, b) { return a + b; }
    var pieces = ['', 'a', '\x00\x80\xe9\xff', '\u0100', '\ud800', '\udc00',
                  'abcdefghijklmnopqrstuvw', 'abcdefghijklmnopqrstuvwx'];
    var retained = [], events = '';
    for (var round = 0; round < 160; round++) {
        var a = pieces[round % pieces.length];
        var b = pieces[(round * 3 + 1) % pieces.length];
        var value = join(a, b);
        if (value.length !== a.length + b.length) throw Error('concat length');
        for (var i = 0; i < value.length; i++) {
            var expected = i < a.length ? a.charCodeAt(i) : b.charCodeAt(i - a.length);
            if (value.charCodeAt(i) !== expected) throw Error('concat code unit');
        }
        retained.push(value);
        if (JSON.parse(JSON.stringify(value)) !== value) throw Error('concat round trip');
    }
    var left = { [Symbol.toPrimitive]: function (hint) {
        if (hint !== 'default') throw Error('left hint');
        events += 'L';
        for (var n = 0; n < 20; n++) retained.push({value: join('x', String(n))});
        return '\xe9';
    }};
    var right = { [Symbol.toPrimitive]: function (hint) {
        if (hint !== 'default') throw Error('right hint');
        events += 'R';
        return '\xff';
    }};
    if (join(left, right) !== '\xe9\xff' || events !== 'LR') throw Error('concat coercion');
    var token = {};
    left[Symbol.toPrimitive] = function () { events += 'T'; throw token; };
    try { join(left, right); throw Error('missing exception'); }
    catch (error) { if (error !== token) throw error; }
    if (events !== 'LRT' || retained[0] !== 'a') throw Error('concat roots/order');
    return 'short concat ok';
})();
