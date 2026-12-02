// `{...source}` in compiled code over plain objects, getters, proxies, nullish values, strings,
// arrays, symbols and key order.
var objectSpreadResult = (function () {
    var calls = 0;
    var sym = Symbol('s');
    var proto = { inherited: 1 };
    function make(i) {
        var o = Object.create(proto);
        o.a = i;
        o.b = 'b' + i;
        o[sym] = i * 2;
        Object.defineProperty(o, 'hidden', { value: 1, enumerable: false });
        return o;
    }
    var getter = { get g() { calls++; return 'got'; } };
    var logged = [];
    var proxy = new Proxy({ p: 1, q: 2 }, {
        ownKeys: function (t) { logged.push('keys'); return Reflect.ownKeys(t); },
        get: function (t, k) { logged.push('get ' + String(k)); return t[k]; },
    });
    function spread(o, extra) { var r = { first: 0, ...o, last: extra, a: -1 }; return r; }
    function describe(r) { return Object.keys(r).join(',') + '|' + r.a + ',' + r.b + ',' + r.last + ',' + (r[sym] === undefined ? '-' : r[sym]) + ',' + ('inherited' in r) + ',' + ('hidden' in r); }
    var acc = 0, text = '';
    for (var round = 0; round < 3000; round++) {
        var d = describe(spread(make(round), round));
        acc = (acc * 31 + d.length + d.charCodeAt(d.length - 1)) % 1000000007;
        if (spread(null, 1).last !== 1 || spread(undefined, 2).last !== 2) return 'nullish';
        if (Object.keys(spread('xy', 3)).join() !== '0,1,first,last,a') return 'string ' + Object.keys(spread('xy', 3)).join();
        if (spread([7, 8], 4)[1] !== 8) return 'array';
    }
    text += acc + ' ' + describe(spread(getter, 5)) + ' ' + calls;
    var p = spread(proxy, 6);
    text += ' ' + Object.keys(p).join() + ' ' + logged.join(';');
    var want = '1392982 first,g,last,a|-1,undefined,5,-,false,false 1 first,p,q,last,a keys;get p;get q';
    return text === want ? 'spread ok' : 'spread wrong: ' + text;
})();
