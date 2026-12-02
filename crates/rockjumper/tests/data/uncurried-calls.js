// `call` bound to a method, compiled as the method's own call, across receivers, bound and missing
// arguments, throws, a `this` that is no function and a site whose method changes.
var uncurriedCallsResult = (function () {
    var uncurryThis = Function.prototype.bind.bind(Function.prototype.call);
    var IndexOf = uncurryThis(String.prototype.indexOf);
    var Slice = uncurryThis(String.prototype.slice);
    var Push = uncurryThis(Array.prototype.push);
    var Join = uncurryThis(Array.prototype.join);
    var MapGet = uncurryThis(Map.prototype.get);
    var HasOwn = uncurryThis(Object.prototype.hasOwnProperty);
    var Strict = uncurryThis(function (a, b) { 'use strict'; return [typeof this, this, a, b]; });
    var Sloppy = uncurryThis(function (a) { return [this === globalThis, typeof this, a]; });
    var Preset = Function.prototype.call.bind(String.prototype.slice, 'abcdef');
    var NotCallable = Function.prototype.call.bind({});
    var map = new Map([['k', 'v']]);
    var record = { own: 1 };
    var acc = 0, seen = {};
    function note(text) {
        seen[text] = true;
        acc = (acc * 31 + text.length + text.charCodeAt(text.length - 1)) % 1000000007;
    }
    function either(f, x) { return f(x, 1, 3); }
    // Called three times, as a native throwing into a compiled handler sends its frame back.
    function throws() {
        try { IndexOf(null, 'a'); } catch (error) { note(error.constructor.name + ': ' + error.message); }
        try { NotCallable(1); } catch (error) { note(error.constructor.name); }
        try { Slice(); } catch (error) { note(error.constructor.name + ': ' + error.message); }
    }
    for (var round = 0; round < 3000; round++) {
        var list = [];
        Push(list, round, 'b');
        note([IndexOf('a=1&b=2', '&', round % 4), Slice('abcdef', round % 3, 5), Join(list, '-'),
            MapGet(map, 'k'), HasOwn(record, 'own'), HasOwn(record, 'toString')].join());
        note(JSON.stringify(Strict(round % 2 ? 'r' : undefined, round)));
        note(JSON.stringify(Strict()));
        note(JSON.stringify(Sloppy(round % 2 ? 'text' : undefined, 1)));
        note(Preset(round % 4, 5) + Preset());
        note(String(either(round % 2 ? Slice : IndexOf, 'xyz' + round)));
        if (round % 1000 === 0) throws();
    }
    return acc + ' ' + Object.keys(seen).length;
})();
