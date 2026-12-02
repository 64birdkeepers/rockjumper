(function () {
    function equal(actual, expected) {
        if (!Object.is(actual, expected)) throw new Error('code point: ' + actual + ' != ' + expected);
    }
    function typeError(action) {
        var caught = false;
        try { action(); } catch (e) { caught = e instanceof TypeError; }
        equal(caught, true);
    }
    var original = String.prototype.codePointAt;
    function read(text, index) { return text.codePointAt(index); }
    function pending(text, index) {
        var held = {value: 7};
        return text.codePointAt(index) + held.value;
    }
    function changing(text, action) { return text.codePointAt(action()); }
    function zero() { return 0; }
    for (var warm = 0; warm < 640; warm++) {
        equal(read('abcdef', warm % 6), 97 + warm % 6);
        equal(read('\u00e9\u0100\ud834\udf06', 2), 0x1d306);
        equal(pending('A', 0), 72);
        equal(changing('A', zero), 65);
    }
    var cases = [
        ['', 0, undefined], ['A', -1, undefined], ['A', 1, undefined],
        ['AB', 1.9, 66], ['AB', -0.8, 65], ['AB', -0, 65], ['AB', NaN, 65],
        ['AB', undefined, 65], ['AB', '1', 66], ['AB', Infinity, undefined],
        ['AB', -Infinity, undefined], ['AB', 0x10000000000, undefined],
        ['\ud834\udf06', 0, 0x1d306], ['\ud834\udf06', 1, 0xdf06],
        ['\ud834X', 0, 0xd834], ['\ud834', 0, 0xd834], ['\udf06', 0, 0xdf06],
        ['\ud834\ud834\udf06', 0, 0xd834], ['\ud834\ud834\udf06', 1, 0x1d306]
    ];
    for (var c of cases) equal(read(c[0], c[1]), c[2]);
    var prefix = 'x'.repeat(4096);
    var rope = prefix + '\ud834' + '\udf06y';
    equal(read(rope, 4096), 0x1d306);
    equal(pending(prefix + '\ud834' + '\udf06', 4096), 0x1d306 + 7);
    equal(read(rope.substring(4096, 4097), 0), 0xd834);
    equal(read(rope.substring(4096, 4098), 0), 0x1d306);
    equal(read(rope.substring(4097, 4098), 0), 0xdf06);
    var events = '';
    var receiver = {toString: function () {
        events += 's'; if (typeof gc === 'function') gc(); return '\ud834\udf06';
    }};
    var index = {valueOf: function () {
        events += 'i'; if (typeof gc === 'function') gc(); return 0;
    }};
    equal(original.call(receiver, index), 0x1d306);
    equal(events, 'si');
    var boxed = new String('A');
    boxed.toString = function () { return 'B'; };
    equal(read(boxed, 0), 66);
    boxed[Symbol.toPrimitive] = function (hint) { equal(hint, 'string'); return 'C'; };
    equal(read(boxed, 0), 67);
    equal(boxed.charAt(0), 'C'); equal(boxed.charCodeAt(0), 67); equal(boxed.slice(0), 'C');
    equal(String.prototype.toString.call(boxed), 'A');
    equal(String.prototype.valueOf.call(boxed), 'A');
    equal(original.call(1234, 1), 50);
    equal('A'.codePointAt(), 65);
    var extra = 0;
    equal('A'.codePointAt(0, ++extra), 65); equal(extra, 1);
    typeError(function () { read('A', 0n); });
    typeError(function () { read('A', Symbol()); });
    events = '';
    typeError(function () { original.call(null, index); });
    typeError(function () { original.call(undefined, index); });
    typeError(function () { original.call(Symbol(), index); });
    equal(events, '');
    // Strict receiver checking is deliberate for the replacement, unlike sloppy this coercion.
    var fake = function (position) { 'use strict'; equal(this, 'A'); return 900 + position; };
    try {
        equal(changing('A', function () { String.prototype.codePointAt = fake; return 0; }), 65);
        equal(read('A', 1), 901);
        var gets = 0;
        Object.defineProperty(String.prototype, 'codePointAt', {configurable: true, get: function () {
            gets++; return original;
        }});
        equal(read('A', 0), 65); equal(gets, 1);
    } finally {
        Object.defineProperty(String.prototype, 'codePointAt', {
            value: original, writable: true, configurable: true
        });
    }
    var custom = {codePointAt: function (i) { equal(this, custom); return i + 1000; }};
    equal(read(custom, 2), 1002);
    equal(read('A', 0), 65);
    globalThis.codePointResult = 'code points ok';
})();
